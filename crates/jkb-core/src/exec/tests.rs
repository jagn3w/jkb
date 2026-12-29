//! The run-request record's rules: the fold, at most one run, the pin, expiry, the runner, and that
//! neither `jkb undo` nor a queue client can rewrite what was asked or what it ended with.

use proptest::prelude::*;

use super::{
    begin, decline, expire_if_ended, expire_session, finish, get, list, output, output_of,
    parse_id, refuse, request, status, topic, withdraw, Ask, Begun, ExecState, ExecTarget,
    ExpireReason, Filter, Finished, Outcome, RefuseReason, Requested, Requester, TreePin,
    DEFAULT_TIMEOUT_MS, EXPIRES_AFTER_MS, MAX_ARGV_BYTES, MAX_CHUNK_BYTES, MAX_TIMEOUT_MS,
};
use crate::claude_session::{self, Process};
use crate::mq::{self, Draft, QueueError, TopicSpec};
use crate::{Db, Error};

const T0: i64 = 1_800_000_000_000;

fn pin(n: u8) -> TreePin {
    TreePin {
        head: format!("{n:02x}").repeat(20),
        changes: format!("{n:02x}").repeat(32),
    }
}

fn who(session: &str) -> Requester {
    Requester {
        session: session.to_owned(),
        agent_type: Some("implementer".to_owned()),
        agent_id: None,
        role: "implementer".to_owned(),
        task: None,
    }
}

fn ask(argv: &[&str], pin_: Option<TreePin>) -> Ask {
    Ask {
        target: ExecTarget::Host,
        dir: "/w/repo".to_owned(),
        dir_side: ExecTarget::Host,
        argv: argv.iter().map(|s| (*s).to_owned()).collect(),
        reason: "run the gate the sandbox cannot".to_owned(),
        pin: pin_,
        timeout_ms: None,
    }
}

fn try_req(db: &Db, r: &Requester, a: &Ask, now: i64) -> crate::Result<Requested> {
    let (r, a) = (r.clone(), a.clone());
    db.write_txn("t", move |c, m| request(c, m, &r, &a, now))
}

fn req(db: &Db, r: &Requester, a: &Ask, now: i64) -> Requested {
    try_req(db, r, a, now).unwrap()
}

fn try_begin(db: &Db, id: i64, p: Option<TreePin>, runner: &str, now: i64) -> crate::Result<Begun> {
    try_repin(db, id, p, None, runner, now)
}

fn try_repin(
    db: &Db,
    id: i64,
    p: Option<TreePin>,
    base: Option<&str>,
    runner: &str,
    now: i64,
) -> crate::Result<Begun> {
    let (runner, base) = (runner.to_owned(), base.map(str::to_owned));
    db.write_txn("t", move |c, m| {
        begin(c, m, id, p.as_ref(), base.as_deref(), &runner, now)
    })
}

fn try_finish(
    db: &Db,
    id: i64,
    runner: &str,
    outcome: Outcome,
    status_: Option<i64>,
    now: i64,
) -> crate::Result<super::ExecRow> {
    let runner = runner.to_owned();
    db.write_txn("t", move |c, m| {
        finish(
            c,
            m,
            id,
            &Finished {
                runner: &runner,
                outcome,
                exit_status: status_,
                tail: b"ok\n",
                total_bytes: 3,
                log_path: Some("/logs/exec-1.log"),
            },
            now,
        )
    })
}

fn row(db: &Db, id: i64) -> super::ExecRow {
    db.read(move |c| get(c, id)).unwrap().unwrap()
}

fn messages(db: &Db, id: i64) -> Vec<(String, serde_json::Value)> {
    db.read(move |c| super::follow(c, id, 0, 256, T0))
        .unwrap()
        .into_iter()
        .map(|m| (m.kind, m.payload))
        .collect()
}

fn is_stale(e: &Error) -> bool {
    matches!(e, Error::Stale(_))
}

fn is_invalid(e: &Error) -> bool {
    matches!(e, Error::Types(jkb_types::Error::Validation(_)))
}

#[test]
fn a_request_is_pending_with_the_defaults_and_its_own_topic() {
    let db = Db::open_in_memory().unwrap();
    let r = req(
        &db,
        &who("s1"),
        &ask(&["./scripts/check.sh"], Some(pin(1))),
        T0,
    );
    assert!(!r.folded);
    assert_eq!(r.row.state, ExecState::Pending);
    assert_eq!(r.row.expires_at, T0 + EXPIRES_AFTER_MS);
    assert_eq!(r.row.ask.timeout_ms, Some(DEFAULT_TIMEOUT_MS));
    assert_eq!(r.row.ask.argv, vec!["./scripts/check.sh".to_owned()]);
    assert_eq!(r.row.wire_id(), format!("exec-{}", r.row.id));
    assert_eq!(parse_id(&r.row.wire_id()).unwrap(), r.row.id);
    assert!(
        messages(&db, r.row.id).is_empty(),
        "the topic exists, and holds nothing yet"
    );
}

#[test]
fn an_identical_pending_request_folds_and_nothing_else_does() {
    let db = Db::open_in_memory().unwrap();
    let a = ask(&["make", "test"], Some(pin(1)));
    let first = req(&db, &who("s1"), &a, T0);
    let again = req(&db, &who("s1"), &a, T0 + 1);
    assert!(again.folded, "the same session asked the same thing twice");
    assert_eq!(again.row.id, first.row.id);

    // Another session, another pin, another argv, another target, another directory: new rows.
    let distinct = [
        (who("s2"), a.clone()),
        (who("s1"), ask(&["make", "test"], Some(pin(2)))),
        (who("s1"), ask(&["make", "test"], None)),
        (who("s1"), ask(&["make", "check"], Some(pin(1)))),
        (
            who("s1"),
            Ask {
                target: ExecTarget::Container,
                ..a.clone()
            },
        ),
        (
            who("s1"),
            Ask {
                dir: "/w/other".to_owned(),
                ..a.clone()
            },
        ),
    ];
    let mut ids = vec![first.row.id];
    for (r, x) in &distinct {
        let got = req(&db, r, x, T0 + 2);
        assert!(!got.folded, "{x:?} from {} folded", r.session);
        assert!(!ids.contains(&got.row.id));
        ids.push(got.row.id);
    }
}

#[test]
fn a_request_no_longer_pending_absorbs_nothing() {
    let db = Db::open_in_memory().unwrap();
    let a = ask(&["make"], None);
    let first = req(&db, &who("s1"), &a, T0);
    db.write_txn("t", move |c, m| {
        decline(c, m, first.row.id, "ask for `make check`", T0 + 1)
    })
    .unwrap();
    let again = req(&db, &who("s1"), &a, T0 + 2);
    assert!(
        !again.folded,
        "a declined request is answered; asking again is a new request"
    );
    assert_ne!(again.row.id, first.row.id);
}

#[test]
fn an_expired_request_absorbs_nothing() {
    let db = Db::open_in_memory().unwrap();
    let a = ask(&["make"], None);
    let first = req(&db, &who("s1"), &a, T0);
    let later = req(&db, &who("s1"), &a, T0 + EXPIRES_AFTER_MS);
    assert!(!later.folded);
    assert_eq!(row(&db, first.row.id).state, ExecState::Expired);
}

#[test]
fn a_request_runs_at_most_once() {
    let db = Db::open_in_memory().unwrap();
    let id = req(&db, &who("s1"), &ask(&["make"], Some(pin(1))), T0)
        .row
        .id;
    let Begun::Running(r) = try_begin(&db, id, Some(pin(1)), "app:1", T0 + 1).unwrap() else {
        panic!("not running")
    };
    assert_eq!(r.state, ExecState::Running);
    assert_eq!(r.runner.as_deref(), Some("app:1"));
    assert_eq!(r.started_at, Some(T0 + 1));
    for runner in ["app:1", "app:2"] {
        let e = try_begin(&db, id, Some(pin(1)), runner, T0 + 2).unwrap_err();
        assert!(is_stale(&e), "a second begin ran: {e}");
    }
    let kinds: Vec<_> = messages(&db, id)
        .into_iter()
        .map(|(k, p)| (k, p["state"].clone()))
        .collect();
    assert_eq!(
        kinds,
        vec![("exec.decision".to_owned(), serde_json::json!("running"))]
    );
}

#[test]
fn a_changed_pin_refuses_the_request_for_good() {
    let db = Db::open_in_memory().unwrap();
    let id = req(&db, &who("s1"), &ask(&["make"], Some(pin(1))), T0)
        .row
        .id;
    let Begun::Refused(r) = try_begin(&db, id, Some(pin(2)), "app", T0 + 1).unwrap() else {
        panic!("a different tree ran")
    };
    assert_eq!(r.state, ExecState::Refused);
    assert_eq!(r.refuse_reason, Some(RefuseReason::TreeChanged));
    assert!(is_stale(
        &try_begin(&db, id, Some(pin(1)), "app", T0 + 2).unwrap_err()
    ));

    // A pin against no pin, either way round, is a change too.
    let none = req(&db, &who("s1"), &ask(&["ls"], None), T0).row.id;
    assert!(matches!(
        try_begin(&db, none, Some(pin(1)), "app", T0 + 1).unwrap(),
        Begun::Refused(_)
    ));
    let some = req(&db, &who("s1"), &ask(&["ls"], Some(pin(3))), T0).row.id;
    assert!(matches!(
        try_begin(&db, some, None, "app", T0 + 1).unwrap(),
        Begun::Refused(_)
    ));
    let msgs = messages(&db, id);
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].1["refuse_reason"], "tree_changed");
}

/// A clean checkout of base `sha`: the pin `jkb exec pin --commit <sha>` answers, labelled with it.
fn checkout_of(sha: &str, n: u8) -> TreePin {
    TreePin {
        head: sha.to_owned(),
        changes: format!("{n:02x}").repeat(32),
    }
}

const BASE: &str = "c8aece5c00000000000000000000000000000000";

#[test]
fn a_tree_that_is_a_clean_checkout_of_the_verified_base_is_re_pinned_and_runs() {
    let db = Db::open_in_memory().unwrap();
    let id = req(
        &db,
        &who("s1"),
        &ask(&["jkb", "workflow"], Some(pin(1))),
        T0,
    )
    .row
    .id;
    let onto = checkout_of(BASE, 9);
    let Begun::Running(r) =
        try_repin(&db, id, Some(onto.clone()), Some(BASE), "app", T0 + 1).unwrap()
    else {
        panic!("a re-pin onto the verified base did not run")
    };
    assert_eq!(r.state, ExecState::Running);
    assert_eq!(r.runner.as_deref(), Some("app"));
    assert_eq!(
        r.ask.pin.as_ref(),
        Some(&onto),
        "it runs on the pin it was re-pinned onto"
    );
    assert_eq!(r.filed_pin, Some(pin(1)), "the filed pin is kept beside it");
    assert_eq!(r.repin_base.as_deref(), Some(BASE));
    assert_eq!(row(&db, id), r, "as stored");
    // The re-pin is audited by the move's own entry: the filed pin before, the base's after.
    let (before, after): (String, String) = db
        .read(move |c| {
            Ok(c.query_row(
                "SELECT before, after FROM changelog WHERE entity_type = 'exec_requests' \
                   AND entity_id = ?1 AND op = 'update'",
                [id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    let json = |t: &str| serde_json::from_str::<serde_json::Value>(t).unwrap();
    assert_eq!(json(&before)["pin_head"], pin(1).head);
    assert_eq!(json(&before)["pin_changes"], pin(1).changes);
    assert_eq!(json(&before)["state"], "pending");
    assert_eq!(json(&after)["pin_head"], BASE);
    assert_eq!(json(&after)["pin_changes"], onto.changes);
    assert_eq!(json(&after)["state"], "running");
    // It ran once: a second begin, re-pin or not, is stale.
    assert!(is_stale(
        &try_repin(&db, id, Some(onto), Some(BASE), "app", T0 + 2).unwrap_err()
    ));

    // Its result names the label it was filed at and the base it ran on.
    db.write_txn("t", move |c, m| {
        finish(
            c,
            m,
            id,
            &Finished {
                runner: "app",
                outcome: Outcome::Exited,
                exit_status: Some(0),
                tail: b"",
                total_bytes: 0,
                log_path: None,
            },
            T0 + 3,
        )
    })
    .unwrap();
    let text = super::delivery_text(&row(&db, id), None, &delivery());
    let line = text.lines().nth(2).unwrap();
    assert_eq!(
        line,
        format!(
            "re-pinned: filed at HEAD {}, its tree changed, and it ran on a clean checkout of the \
             verified base {BASE}",
            pin(1).head
        ),
        "{text}"
    );
}

#[test]
fn a_re_pin_the_request_cannot_take_is_an_error_that_consumes_nothing() {
    let db = Db::open_in_memory().unwrap();
    let id = req(&db, &who("s1"), &ask(&["make"], Some(pin(1))), T0)
        .row
        .id;
    let pending = |db: &Db| row(db, id).state == ExecState::Pending;
    // The pin given is not labelled with the base: not a clean checkout of it.
    let e = try_repin(&db, id, Some(pin(2)), Some(BASE), "app", T0 + 1).unwrap_err();
    assert!(is_invalid(&e), "{e:?}");
    assert!(pending(&db));
    // The request's own pin needs no re-pin.
    let e = try_repin(&db, id, Some(pin(1)), Some(&pin(1).head), "app", T0 + 1).unwrap_err();
    assert!(is_invalid(&e), "{e:?}");
    assert!(pending(&db));
    // No pin to re-pin onto.
    let e = try_repin(&db, id, None, Some(BASE), "app", T0 + 1).unwrap_err();
    assert!(is_invalid(&e), "{e:?}");
    assert!(pending(&db));
    // A malformed base.
    let e = try_repin(
        &db,
        id,
        Some(checkout_of(BASE, 9)),
        Some("HEAD"),
        "app",
        T0 + 1,
    )
    .unwrap_err();
    assert!(is_invalid(&e), "{e:?}");
    assert!(pending(&db));
    // A request filed with no pin has nothing to re-pin.
    let none = req(&db, &who("s1"), &ask(&["ls"], None), T0).row.id;
    let e = try_repin(
        &db,
        none,
        Some(checkout_of(BASE, 9)),
        Some(BASE),
        "app",
        T0 + 1,
    )
    .unwrap_err();
    assert!(is_invalid(&e), "{e:?}");
    assert_eq!(row(&db, none).state, ExecState::Pending);
    // Nothing was published either: every refusal above was before any move.
    assert!(messages(&db, id).is_empty());
    // And with none of it, the request still begins as ever.
    assert!(matches!(
        try_begin(&db, id, Some(pin(1)), "app", T0 + 2).unwrap(),
        Begun::Running(_)
    ));
}

#[test]
fn the_schema_holds_a_re_pin_to_its_shape() {
    let db = Db::open_in_memory().unwrap();
    let id = req(&db, &who("s1"), &ask(&["make"], Some(pin(1))), T0)
        .row
        .id;
    let raw = |db: &Db, sql: &str| {
        let sql = sql.replace("?1", &id.to_string());
        db.write_txn("t", move |c, _| Ok(c.execute_batch(&sql)?))
    };
    let refused = |r: crate::Result<()>, what: &str| {
        let e = r.expect_err(what);
        assert!(e.to_string().contains("exec repin"), "{what}: {e}");
    };
    let record = "INSERT INTO exec_output (request_id, filed_pin_head, filed_pin_changes, \
                    repin_base) SELECT id, pin_head, pin_changes, \
                    'c8aece5c00000000000000000000000000000000' FROM exec_requests WHERE id = ?1;";
    let begun_onto_base = "UPDATE exec_requests SET state = 'running', runner = 'app', \
                             started_at = 1, pin_head = 'c8aece5c00000000000000000000000000000000' \
                           WHERE id = ?1;";
    // A pinned standalone request's pin never changes on its own: not while pending, not with no
    // re-pin recorded.
    refused(
        raw(
            &db,
            "UPDATE exec_requests SET pin_changes = '00' || substr(pin_changes, 3) WHERE id = ?1",
        ),
        "a pin changed while pending",
    );
    refused(
        raw(&db, begun_onto_base),
        "a pin changed with no re-pin recorded",
    );
    // With one recorded, still not while it stays pending, nor onto a pin not labelled with the base.
    refused(
        raw(
            &db,
            &format!(
                "{record} UPDATE exec_requests SET \
                   pin_head = 'c8aece5c00000000000000000000000000000000' WHERE id = ?1;"
            ),
        ),
        "a re-pin that stays pending",
    );
    refused(
        raw(
            &db,
            &format!(
                "{record} UPDATE exec_requests SET state = 'running', runner = 'app', \
                   started_at = 1, pin_changes = '00' || substr(pin_changes, 3) WHERE id = ?1;"
            ),
        ),
        "a re-pin not onto its base",
    );
    // A re-pin is recorded whole, and for the pin the request holds.
    refused(
        raw(
            &db,
            "INSERT INTO exec_output (request_id, repin_base) \
               VALUES (?1, 'c8aece5c00000000000000000000000000000000');",
        ),
        "half a re-pin",
    );
    refused(
        raw(
            &db,
            "INSERT INTO exec_output (request_id, filed_pin_head, filed_pin_changes, repin_base) \
               SELECT id, pin_head, substr(pin_changes, 3) || '00', \
                 'c8aece5c00000000000000000000000000000000' FROM exec_requests WHERE id = ?1;",
        ),
        "a re-pin of a pin the request was not filed with",
    );
    assert_eq!(row(&db, id).state, ExecState::Pending);
    assert_eq!(
        row(&db, id).repin_base,
        None,
        "every refusal took its record with it"
    );
    // The whole re-pin, written by hand, is what `begin` writes: the schema lets it through.
    raw(&db, &format!("{record} {begun_onto_base}")).unwrap();
    assert_eq!(row(&db, id).repin_base.as_deref(), Some(BASE));
}

#[test]
fn the_schema_holds_a_recorded_re_pin_and_never_adds_one_to_a_run() {
    let db = Db::open_in_memory().unwrap();
    let refused = |r: crate::Result<()>, what: &str| {
        let e = r.expect_err(what);
        assert!(e.to_string().contains("exec repin"), "{what}: {e}");
    };
    // On a request `begin` re-pinned: the re-pin never changes, and the pin it ran on stays.
    let other = req(&db, &who("s1"), &ask(&["make"], Some(pin(1))), T0)
        .row
        .id;
    try_repin(
        &db,
        other,
        Some(checkout_of(BASE, 9)),
        Some(BASE),
        "app",
        T0 + 1,
    )
    .unwrap();
    let raw_other = |sql: &str| {
        let sql = sql.replace("?1", &other.to_string());
        db.write_txn("t", move |c, _| Ok(c.execute_batch(&sql)?))
    };
    for (sql, what) in [
        (
            "UPDATE exec_output SET repin_base = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa' \
               WHERE request_id = ?1",
            "re-setting the base",
        ),
        (
            "UPDATE exec_output SET filed_pin_head = NULL, filed_pin_changes = NULL, \
               repin_base = NULL WHERE request_id = ?1",
            "clearing the re-pin",
        ),
        (
            "UPDATE exec_requests SET pin_changes = '00' || substr(pin_changes, 3) WHERE id = ?1",
            "changing the pin it ran on",
        ),
    ] {
        refused(raw_other(sql), what);
    }
    assert_eq!(row(&db, other).repin_base.as_deref(), Some(BASE));
    assert_eq!(row(&db, other).filed_pin, Some(pin(1)));

    // A run that began without one is never given one afterwards.
    let plain = req(&db, &who("s1"), &ask(&["make"], Some(pin(1))), T0)
        .row
        .id;
    try_begin(&db, plain, Some(pin(1)), "app", T0 + 1).unwrap();
    let e = db
        .write_txn("t", move |c, _| {
            Ok(c.execute(
                "UPDATE exec_output SET filed_pin_head = ?2, filed_pin_changes = ?3, \
                   repin_base = ?4 WHERE request_id = ?1",
                rusqlite::params![plain, pin(1).head, pin(1).changes, BASE],
            )?)
        })
        .unwrap_err();
    assert!(
        e.to_string().contains("never on a run already under way"),
        "{e}"
    );
}

#[test]
fn a_standalone_tree_changed_refusal_says_what_would_have_survived_and_a_step_s_does_not() {
    let db = Db::open_in_memory().unwrap();
    let id = req(&db, &who("s1"), &ask(&["make"], Some(pin(1))), T0)
        .row
        .id;
    let Begun::Refused(r) = try_begin(&db, id, Some(pin(2)), "app", T0 + 1).unwrap() else {
        panic!("a different tree ran")
    };
    let text = super::delivery_text(&r, None, &delivery());
    let head = text.lines().next().unwrap();
    for said in [
        "no longer the tree it was filed from",
        "not a clean checkout of the verified base",
        "ask again from the tree as it is now",
    ] {
        assert!(head.contains(said), "{head}");
    }
    let mut step = r;
    step.chain = Some(super::ChainLink {
        id: 1,
        pos: 2,
        pin_mode: super::PinMode::Filed,
    });
    let text = super::delivery_text(&step, None, &delivery());
    assert!(
        text.lines()
            .next()
            .unwrap()
            .ends_with("refused: tree changed: run the gate the sandbox cannot"),
        "{text}"
    );
}

#[test]
fn a_begin_after_the_expiry_expires_it() {
    let db = Db::open_in_memory().unwrap();
    let id = req(&db, &who("s1"), &ask(&["make"], None), T0).row.id;
    let got = try_begin(&db, id, None, "app", T0 + EXPIRES_AFTER_MS).unwrap();
    let Begun::Expired(r) = got else {
        panic!("an expired request ran: {got:?}")
    };
    assert_eq!(r.state, ExecState::Expired);
    assert!(r.note.unwrap().contains("a day"));
    assert!(
        is_stale(&try_begin(&db, id, None, "app", T0 + EXPIRES_AFTER_MS + 1).unwrap_err()),
        "a later begin of an expired request is refused like any answered one"
    );
}

#[test]
fn a_read_after_the_expiry_sees_it_expired() {
    let db = Db::open_in_memory().unwrap();
    let id = req(&db, &who("s1"), &ask(&["make"], None), T0).row.id;
    let (r, _) = db
        .write_txn("t", move |c, m| status(c, m, id, T0 + EXPIRES_AFTER_MS - 1))
        .unwrap()
        .unwrap();
    assert_eq!(r.state, ExecState::Pending);
    let (rows, _) = db
        .write_txn("t", |c, m| {
            list(c, m, Filter::default(), None, T0 + EXPIRES_AFTER_MS)
        })
        .unwrap();
    assert_eq!(rows[0].state, ExecState::Expired);
}

#[test]
fn a_session_s_end_expires_its_pending_requests_only() {
    let db = Db::open_in_memory().unwrap();
    let pending = req(&db, &who("s1"), &ask(&["a"], None), T0).row.id;
    let running = req(&db, &who("s1"), &ask(&["b"], None), T0).row.id;
    let other = req(&db, &who("s2"), &ask(&["a"], None), T0).row.id;
    assert!(matches!(
        try_begin(&db, running, None, "app", T0 + 1).unwrap(),
        Begun::Running(_)
    ));
    db.write_txn("t", |c, m| {
        let p = Process {
            session: "s1",
            pid: "10",
            instance: "h",
        };
        claude_session::started(c, m, &p, "/w", "startup", T0)?;
        claude_session::ended(c, m, &p, "exit", T0 + 2)?;
        expire_if_ended(c, m, "s1", T0 + 2)
    })
    .unwrap();
    let r = row(&db, pending);
    assert_eq!(r.state, ExecState::Expired);
    assert!(r.note.unwrap().contains("session ended"));
    assert_eq!(
        row(&db, running).state,
        ExecState::Running,
        "an approved run runs on"
    );
    assert_eq!(
        row(&db, other).state,
        ExecState::Pending,
        "another session's request is not its"
    );
    assert_eq!(
        messages(&db, pending).last().unwrap().1["state"],
        "expired",
        "the waiting session is told"
    );
}

#[test]
fn a_session_still_held_by_another_process_keeps_its_requests() {
    let db = Db::open_in_memory().unwrap();
    let id = req(&db, &who("s1"), &ask(&["a"], None), T0).row.id;
    db.write_txn("t", |c, m| {
        let a = Process {
            session: "s1",
            pid: "10",
            instance: "h",
        };
        let b = Process {
            session: "s1",
            pid: "11",
            instance: "h",
        };
        claude_session::started(c, m, &a, "/w", "startup", T0)?;
        claude_session::started(c, m, &b, "/w", "startup", T0)?;
        claude_session::ended(c, m, &a, "exit", T0 + 1)?;
        expire_if_ended(c, m, "s1", T0 + 1)
    })
    .unwrap();
    assert_eq!(row(&db, id).state, ExecState::Pending);
    // …and once the last holder is proved gone, it expires.
    db.write_txn("t", |c, m| {
        let b = Process {
            session: "s1",
            pid: "11",
            instance: "h",
        };
        claude_session::gone(c, m, &b, T0 + 2)?;
        expire_if_ended(c, m, "s1", T0 + 2)
    })
    .unwrap();
    assert_eq!(row(&db, id).state, ExecState::Expired);
}

#[test]
fn expire_session_counts_what_it_expired() {
    let db = Db::open_in_memory().unwrap();
    req(&db, &who("s1"), &ask(&["a"], None), T0);
    req(&db, &who("s1"), &ask(&["b"], None), T0);
    let n = db
        .write_txn("t", |c, m| expire_session(c, m, "s1", T0 + 1))
        .unwrap();
    assert_eq!(n, 2);
    let n = db
        .write_txn("t", |c, m| expire_session(c, m, "s1", T0 + 2))
        .unwrap();
    assert_eq!(n, 0);
}

#[test]
fn finish_is_the_runner_s_and_idempotent_for_identical_values() {
    let db = Db::open_in_memory().unwrap();
    let id = req(&db, &who("s1"), &ask(&["make"], None), T0).row.id;
    assert!(
        is_stale(&try_finish(&db, id, "app", Outcome::Exited, Some(0), T0).unwrap_err()),
        "a pending request cannot finish"
    );
    try_begin(&db, id, None, "app", T0 + 1).unwrap();
    assert!(
        is_stale(&try_finish(&db, id, "other", Outcome::Exited, Some(0), T0 + 2).unwrap_err()),
        "another runner cannot finish it"
    );
    let done = try_finish(&db, id, "app", Outcome::Exited, Some(3), T0 + 2).unwrap();
    assert_eq!(done.state, ExecState::Finished);
    assert_eq!(done.exit_status, Some(3));
    let again = try_finish(&db, id, "app", Outcome::Exited, Some(3), T0 + 9).unwrap();
    assert_eq!(again, done, "a retried finish changes nothing");
    assert!(is_stale(
        &try_finish(&db, id, "app", Outcome::Exited, Some(0), T0 + 9).unwrap_err()
    ));
    assert!(is_stale(
        &try_finish(&db, id, "other", Outcome::Exited, Some(3), T0 + 9).unwrap_err()
    ));
    let out = db.read(move |c| output_of(c, id)).unwrap().unwrap();
    assert_eq!(out.tail, b"ok\n");
    assert_eq!(out.total_bytes, 3);
    assert!(!out.truncated);
    assert_eq!(out.log_path.as_deref(), Some("/logs/exec-1.log"));
    let ends: Vec<_> = messages(&db, id)
        .into_iter()
        .filter(|(k, _)| k == "exec.end")
        .collect();
    assert_eq!(ends.len(), 1, "the retry published nothing");
    assert_eq!(ends[0].1["exit_status"], 3);
}

#[test]
fn an_exit_needs_its_status() {
    let db = Db::open_in_memory().unwrap();
    let id = req(&db, &who("s1"), &ask(&["make"], None), T0).row.id;
    try_begin(&db, id, None, "app", T0 + 1).unwrap();
    for o in [Outcome::Exited, Outcome::Signalled] {
        assert!(is_invalid(
            &try_finish(&db, id, "app", o, None, T0 + 2).unwrap_err()
        ));
    }
    let r = try_finish(&db, id, "app", Outcome::TimedOut, None, T0 + 2).unwrap();
    assert_eq!(r.outcome, Some(Outcome::TimedOut));
}

#[test]
fn the_schema_ties_columns_to_the_state() {
    let db = Db::open_in_memory().unwrap();
    let id = req(&db, &who("s1"), &ask(&["make"], None), T0).row.id;
    try_begin(&db, id, None, "app", T0 + 1).unwrap();
    for sql in [
        // finished without an outcome
        "UPDATE exec_requests SET state = 'finished', ended_at = 1 WHERE id = ?1",
        // an exit without its status
        "UPDATE exec_requests SET state = 'finished', ended_at = 1, outcome = 'exited' WHERE id = ?1",
        // refused without a reason
        "UPDATE exec_requests SET state = 'refused' WHERE id = ?1",
        // a reason on a request that is not refused
        "UPDATE exec_requests SET refuse_reason = 'dir_gone' WHERE id = ?1",
        // half a pin
        "UPDATE exec_requests SET pin_head = 'ab' WHERE id = ?1",
        // an empty argv
        "UPDATE exec_requests SET argv = '[]' WHERE id = ?1",
        // a state nobody knows
        "UPDATE exec_requests SET state = 'approved' WHERE id = ?1",
        // running without its start
        "UPDATE exec_requests SET started_at = NULL WHERE id = ?1",
    ] {
        let e = db
            .write_txn("t", move |c, _| Ok(c.execute(sql, [id])?))
            .unwrap_err();
        assert!(e.to_string().contains("CHECK"), "{sql}: {e}");
    }
}

#[test]
fn decline_and_refuse_answer_only_a_pending_request() {
    let db = Db::open_in_memory().unwrap();
    let a = req(&db, &who("s1"), &ask(&["a"], None), T0).row.id;
    let r = db
        .write_txn("t", move |c, m| {
            decline(c, m, a, "ask for `make check` instead", T0 + 1)
        })
        .unwrap();
    assert_eq!(r.state, ExecState::Declined);
    assert_eq!(r.ended_at, Some(T0 + 1));
    let msgs = messages(&db, a);
    assert_eq!(msgs[0].1["note"], "ask for `make check` instead");
    for e in [
        db.write_txn("t", move |c, m| decline(c, m, a, "again", T0 + 2))
            .unwrap_err(),
        db.write_txn("t", move |c, m| {
            refuse(c, m, a, RefuseReason::DirGone, T0 + 2)
        })
        .unwrap_err(),
    ] {
        assert!(is_stale(&e), "{e}");
    }
    let b = req(&db, &who("s1"), &ask(&["b"], None), T0).row.id;
    let r = db
        .write_txn("t", move |c, m| {
            refuse(c, m, b, RefuseReason::AuditRefused, T0 + 1)
        })
        .unwrap();
    assert_eq!(r.refuse_reason, Some(RefuseReason::AuditRefused));
    let missing = db
        .write_txn("t", |c, m| decline(c, m, 999, "x", T0))
        .unwrap_err();
    assert!(
        matches!(missing, Error::Types(jkb_types::Error::NotFound(_))),
        "{missing}"
    );
}

#[test]
fn output_is_the_running_runner_s_and_numbered_from_zero() {
    let db = Db::open_in_memory().unwrap();
    let id = req(&db, &who("s1"), &ask(&["make"], None), T0).row.id;
    let out = |runner: &'static str, bytes: Vec<u8>| {
        db.write_txn("t", move |c, m| output(c, m, id, runner, &bytes, T0 + 5))
    };
    assert!(
        is_stale(&out("app", b"x".to_vec()).unwrap_err()),
        "not running yet"
    );
    try_begin(&db, id, None, "app", T0 + 1).unwrap();
    assert!(is_stale(&out("other", b"x".to_vec()).unwrap_err()));
    assert!(is_invalid(&out("app", Vec::new()).unwrap_err()));
    assert!(is_invalid(
        &out("app", vec![0; MAX_CHUNK_BYTES + 1]).unwrap_err()
    ));
    let (s0, n0) = out("app", b"hello ".to_vec()).unwrap();
    let (s1, n1) = out("app", vec![0xff; MAX_CHUNK_BYTES]).unwrap();
    assert!(s0.is_some() && s1.is_some(), "both were published");
    assert_eq!((n0, n1), (0, 1));
    let chunks: Vec<_> = messages(&db, id)
        .into_iter()
        .filter(|(k, _)| k == "exec.output")
        .collect();
    assert_eq!(chunks[0].1["b64"], "aGVsbG8g");
    assert_eq!(chunks[1].1["n"], 1);
}

#[test]
fn a_malformed_ask_is_refused() {
    let db = Db::open_in_memory().unwrap();
    let big = "x".repeat(MAX_ARGV_BYTES);
    let bad = [
        ask(&[], None),
        ask(&[""], None),
        ask(&["--help"], None),
        ask(&["ls", "a\0b"], None),
        ask(&["ls", &big], None),
        Ask {
            dir: "relative/dir".to_owned(),
            ..ask(&["ls"], None)
        },
        Ask {
            reason: "r".repeat(501),
            ..ask(&["ls"], None)
        },
        Ask {
            reason: "a\nb".to_owned(),
            ..ask(&["ls"], None)
        },
        Ask {
            timeout_ms: Some(MAX_TIMEOUT_MS + 1),
            ..ask(&["ls"], None)
        },
        Ask {
            timeout_ms: Some(0),
            ..ask(&["ls"], None)
        },
        Ask {
            pin: Some(TreePin {
                head: "HEAD".to_owned(),
                changes: "0".repeat(64),
            }),
            ..ask(&["ls"], None)
        },
    ];
    for a in &bad {
        let e = try_req(&db, &who("s1"), a, T0).unwrap_err();
        assert!(is_invalid(&e), "{a:?}: {e}");
    }
    assert!(is_invalid(
        &try_req(&db, &who(""), &ask(&["ls"], None), T0).unwrap_err()
    ));
    let ok = Ask {
        timeout_ms: Some(MAX_TIMEOUT_MS),
        ..ask(&["sh", "-c", "a | b"], None)
    };
    assert_eq!(
        req(&db, &who("s1"), &ok, T0).row.ask.timeout_ms,
        Some(MAX_TIMEOUT_MS)
    );
    for s in ["exec-0", "exec-", "exec-1x", "x", "-3", "exec-+3"] {
        assert!(parse_id(s).is_err(), "{s}");
    }
    assert_eq!(parse_id("7").unwrap(), 7);
}

/// A bare `jkb undo` reaches past run-request entries to the user's last real change — they are
/// written by transactions the user did not choose — while naming one explicitly refuses it by name.
#[test]
fn a_bare_undo_reaches_past_exec_entries_and_an_explicit_one_refuses_them() {
    use crate::item::{self, upsert, NewItem};
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| {
        upsert(
            c,
            m,
            &NewItem {
                uid: "target".to_owned(),
                kind: "note".to_owned(),
                content: None,
                content_hash: None,
                mime: None,
            },
        )
    })
    .unwrap();
    let id = req(&db, &who("s1"), &ask(&["make"], None), T0).row.id;
    db.write_txn("t", move |c, m| decline(c, m, id, "no", T0 + 1))
        .unwrap();
    let exec_txn: i64 = db
        .read(|c| {
            Ok(c.query_row(
                "SELECT MAX(txn_id) FROM changelog WHERE entity_type = 'exec_requests'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();

    db.write_txn("t", crate::undo::undo_last).unwrap();
    assert!(
        db.read(|c| item::id_for_uid(c, "target"))
            .unwrap()
            .is_none(),
        "the bare undo did not reach the user's last real change"
    );
    assert_eq!(
        row(&db, id).state,
        ExecState::Declined,
        "the request was not touched"
    );

    let e = db
        .write_txn("t", move |c, m| crate::undo::undo(c, m, exec_txn))
        .unwrap_err();
    assert!(e.to_string().contains("exec_requests"), "{e}");
    assert_eq!(
        row(&db, id).state,
        ExecState::Declined,
        "nothing was reverted"
    );
}

#[test]
fn a_queue_client_cannot_create_or_send_to_a_request_s_topic() {
    let db = Db::open_in_memory().unwrap();
    let id = req(&db, &who("s1"), &ask(&["make"], None), T0).row.id;
    let t = topic(id);
    let forged = Draft {
        key: t.clone(),
        kind: "exec.end".to_owned(),
        payload: serde_json::json!({"state": "finished", "outcome": "exited", "exit_status": 0}),
        ttl_ms: None,
        producer: "forger".to_owned(),
    };
    let t2 = t.clone();
    let e = db
        .write_txn("t", move |c, m| mq::send(c, m, &t2, &forged, T0))
        .unwrap_err();
    assert!(matches!(e, Error::Queue(QueueError::Invalid { .. })), "{e}");
    let e = db
        .write_txn("t", |c, m| {
            mq::topic_create(c, m, "exec/999", &TopicSpec::default(), T0)
        })
        .unwrap_err();
    assert!(matches!(e, Error::Queue(QueueError::Invalid { .. })), "{e}");
    // Nor read it, subscribe to it, ack in it or list it: the topic is the requester's, read only
    // through `follow`, which `jkb-api` holds to the requester's session.
    let refused = |e: Error| assert!(matches!(e, Error::Queue(QueueError::Invalid { .. })), "{e}");
    let t3 = t.clone();
    refused(
        db.write_txn("t", move |c, m| {
            mq::group_create(c, m, &t3, "wait-1", mq::Start::FromStart, T0)
        })
        .unwrap_err(),
    );
    let t3 = t.clone();
    refused(
        db.write_txn("t", move |c, m| mq::group_delete(c, m, &t3, "g"))
            .unwrap_err(),
    );
    let t3 = t.clone();
    refused(
        db.write_txn("t", move |c, m| mq::poll(c, m, &t3, "g", 10, None, T0))
            .unwrap_err(),
    );
    let t3 = t.clone();
    refused(
        db.write_txn("t", move |c, m| mq::ack(c, m, &t3, "g", 1, T0))
            .unwrap_err(),
    );
    let t3 = t.clone();
    refused(db.read(move |c| mq::tail(c, &t3, 10, T0)).unwrap_err());
    let t3 = t.clone();
    refused(
        db.read(move |c| mq::poll_needed(c, &t3, "g", 10, None, T0))
            .unwrap_err(),
    );
    let t3 = t.clone();
    refused(db.read(move |c| mq::group_count(c, &t3)).unwrap_err());
    let listed = db.read(|c| mq::inspect(c)).unwrap();
    assert!(
        listed.iter().all(|r| !r.name.starts_with("exec/")),
        "inspect lists a request's topic"
    );
    // A name that merely contains the prefix is not reserved.
    db.write_txn("t", |c, m| {
        mq::topic_create(c, m, "x/exec/1", &TopicSpec::default(), T0)
    })
    .unwrap();
}

#[test]
fn every_word_round_trips() {
    for s in ExecState::ALL {
        assert_eq!(ExecState::parse(s.as_str()), Some(*s));
    }
    for s in ExecTarget::ALL {
        assert_eq!(ExecTarget::parse(s.as_str()), Some(*s));
    }
    for s in RefuseReason::ALL {
        assert_eq!(RefuseReason::parse(s.as_str()), Some(*s));
    }
    for s in Outcome::ALL {
        assert_eq!(Outcome::parse(s.as_str()), Some(*s));
    }
    for s in ExpireReason::ALL {
        assert_eq!(ExpireReason::parse(s.as_str()), Some(*s));
    }
    assert!(ExecState::Expired.is_terminal() && !ExecState::Running.is_terminal());
}

/// One step of the at-most-once property: whoever acts, in whatever order, with whatever pin.
#[derive(Debug, Clone)]
enum Step {
    Begin { runner: u8, pin: Option<u8> },
    Decline,
    Refuse,
    Finish { runner: u8 },
    Advance(i64),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        (0u8..2, proptest::option::of(0u8..2))
            .prop_map(|(runner, pin)| Step::Begin { runner, pin }),
        Just(Step::Decline),
        Just(Step::Refuse),
        (0u8..2).prop_map(|runner| Step::Finish { runner }),
        (0i64..EXPIRES_AFTER_MS).prop_map(Step::Advance),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// **A request runs at most once.** However begins, declines, refusals, finishes and the clock
    /// interleave, at most one begin ever succeeds; a terminal state is never left; and `finished` is
    /// reached only through that one begin's runner.
    #[test]
    fn a_request_runs_at_most_once_whatever_the_interleaving(
        stored_pin in proptest::option::of(0u8..2),
        steps in proptest::collection::vec(step(), 1..12),
    ) {
        let db = Db::open_in_memory().unwrap();
        let id = req(&db, &who("s1"), &ask(&["make"], stored_pin.map(pin)), T0).row.id;
        let mut now = T0;
        let mut began: Option<String> = None;
        let mut terminal: Option<ExecState> = None;
        for s in steps {
            now += 1;
            match s {
                Step::Begin { runner, pin: p } => {
                    let name = format!("app:{runner}");
                    if let Ok(Begun::Running(_)) = try_begin(&db, id, p.map(pin), &name, now) {
                        prop_assert!(began.is_none(), "a second begin ran");
                        began = Some(name);
                    }
                }
                Step::Decline => {
                    let _ = db.write_txn("t", move |c, m| decline(c, m, id, "no", now));
                }
                Step::Refuse => {
                    let _ = db.write_txn("t", move |c, m| refuse(c, m, id, RefuseReason::DirGone, now));
                }
                Step::Finish { runner } => {
                    let name = format!("app:{runner}");
                    if try_finish(&db, id, &name, Outcome::Exited, Some(0), now).is_ok() {
                        prop_assert_eq!(Some(name), began.clone(), "finished by a runner that never began it");
                    }
                }
                Step::Advance(ms) => now += ms,
            }
            let state = row(&db, id).state;
            if let Some(t) = terminal {
                prop_assert_eq!(state, t, "left a terminal state");
            }
            if state.is_terminal() {
                terminal = Some(state);
            }
            if state == ExecState::Running || state == ExecState::Finished {
                prop_assert!(began.is_some());
            }
        }
    }

    /// **The fold, and the re-ask.** Whatever sessions ask for whatever, with answers in between,
    /// there is never more than one pending request per (session, argv) — the fold keeps one per pin,
    /// and a re-ask with another pin supersedes the old one — and a request folds exactly when such
    /// a pending request with its pin already existed — into that one. A superseded request is
    /// expired (`superseded`), naming the request that replaced it.
    #[test]
    fn identical_pending_requests_fold_into_one(
        ops in proptest::collection::vec((0u8..2, 0u8..2, proptest::option::of(0u8..2), proptest::bool::weighted(0.2)), 1..20),
    ) {
        let db = Db::open_in_memory().unwrap();
        let mut pending: std::collections::HashMap<(u8, u8, Option<u8>), i64> = std::collections::HashMap::new();
        let mut now = T0;
        for (s, a, p, answer) in ops {
            now += 1;
            let key = (s, a, p);
            let argv = format!("prog{a}");
            let got = req(&db, &who(&format!("s{s}")), &ask(&[&argv], p.map(pin)), now);
            if let Some(id) = pending.get(&key) {
                prop_assert!(got.folded);
                prop_assert_eq!(got.row.id, *id);
            } else {
                prop_assert!(!got.folded);
                let replaced: Vec<_> = pending.keys().filter(|k| (k.0, k.1) == (s, a)).copied().collect();
                let by = got.row.wire_id();
                for k in replaced {
                    let old = row(&db, pending.remove(&k).unwrap());
                    prop_assert_eq!(old.state, ExecState::Expired);
                    prop_assert_eq!(old.expire_reason, Some(ExpireReason::Superseded));
                    prop_assert_eq!(super::superseded_by(&old), Some(by.as_str()));
                }
                pending.insert(key, got.row.id);
            }
            if answer {
                let id = got.row.id;
                db.write_txn("t", move |c, m| decline(c, m, id, "no", now)).unwrap();
                pending.remove(&key);
            }
        }
        let (rows, _) = db.write_txn("t", move |c, m| list(c, m, Filter { state: Some(ExecState::Pending), ..Filter::default() }, None, now)).unwrap();
        prop_assert_eq!(rows.len(), pending.len());
    }
}

#[test]
fn a_run_whose_runner_went_quiet_ends_past_its_timeout_and_grace() {
    let db = Db::open_in_memory().unwrap();
    let id = req(&db, &who("s1"), &ask(&["make"], None), T0).row.id;
    try_begin(&db, id, None, "app", T0).unwrap();
    let due = T0 + DEFAULT_TIMEOUT_MS + super::RUN_GRACE_MS;
    let (r, _) = db
        .write_txn("t", move |c, m| status(c, m, id, due - 1))
        .unwrap()
        .unwrap();
    assert_eq!(
        r.state,
        ExecState::Running,
        "still within its timeout and grace"
    );
    let (r, _) = db
        .write_txn("t", move |c, m| status(c, m, id, due))
        .unwrap()
        .unwrap();
    assert_eq!(r.state, ExecState::Finished);
    assert_eq!(r.outcome, Some(Outcome::Interrupted));
    assert!(r.note.unwrap().contains("never reported an end"));
    let end = messages(&db, id)
        .into_iter()
        .find(|(k, _)| k == "exec.end")
        .unwrap();
    assert_eq!(end.1["outcome"], "interrupted");
    // Another runner cannot finish it.
    assert!(is_stale(
        &try_finish(&db, id, "other", Outcome::Exited, Some(0), due + 1).unwrap_err()
    ));
}

/// `settle` judges by wall-clock age alone, so its `interrupted` is provisional: a runner that was
/// only paused (a host asleep) reports late, and its own output and ending are what is recorded.
#[test]
fn a_late_runner_s_own_report_replaces_a_settled_interrupt() {
    let db = Db::open_in_memory().unwrap();
    let id = req(&db, &who("s1"), &ask(&["make"], None), T0).row.id;
    try_begin(&db, id, None, "app", T0).unwrap();
    let late = T0 + DEFAULT_TIMEOUT_MS + super::RUN_GRACE_MS + 60_000;
    // The runner wakes and reports: its output is still accepted…
    let (seq, n) = db
        .write_txn("t", move |c, m| {
            output(c, m, id, "app", b"still here\n", late)
        })
        .unwrap();
    assert!(seq.is_some());
    assert_eq!(n, 0);
    assert_eq!(
        row(&db, id).outcome,
        Some(Outcome::Interrupted),
        "settle ended it first"
    );
    // …another runner's is not…
    assert!(is_stale(
        &db.write_txn("t", move |c, m| output(c, m, id, "other", b"x", late))
            .unwrap_err()
    ));
    // …and its own ending replaces the assumed one.
    let done = try_finish(&db, id, "app", Outcome::Exited, Some(3), late + 1).unwrap();
    assert_eq!(
        (done.outcome, done.exit_status),
        (Some(Outcome::Exited), Some(3))
    );
    assert_eq!(done.note, None);
    let ends: Vec<_> = messages(&db, id)
        .into_iter()
        .filter(|(k, _)| k == "exec.end")
        .map(|(_, p)| p["outcome"].clone())
        .collect();
    assert_eq!(ends, vec!["interrupted", "exited"]);
    // Once it reported, the ending is its own and is not replaced again.
    assert!(is_stale(
        &try_finish(&db, id, "app", Outcome::Exited, Some(0), late + 2).unwrap_err()
    ));
    assert_eq!(
        try_finish(&db, id, "app", Outcome::Exited, Some(3), late + 3).unwrap(),
        done,
        "an identical retry is still idempotent"
    );
}

#[test]
fn a_re_ask_with_another_timeout_or_side_does_not_fold() {
    let db = Db::open_in_memory().unwrap();
    // Under the repos mount, so the same directory is one the host reaches from either side.
    let a = Ask {
        dir: format!("{}/repo", super::CONTAINER_REPOS),
        ..ask(&["cargo", "test"], None)
    };
    let first = req(&db, &who("s1"), &a, T0);
    // The reason is not part of the fold.
    let reworded = Ask {
        reason: "in other words".to_owned(),
        ..a.clone()
    };
    let again = req(&db, &who("s1"), &reworded, T0 + 1);
    assert!(again.folded);
    assert_eq!(again.row.id, first.row.id);
    let side = Ask {
        dir_side: ExecTarget::Container,
        ..a.clone()
    };
    assert!(!req(&db, &who("s1"), &side, T0 + 1).folded);
    let longer = Ask {
        timeout_ms: Some(MAX_TIMEOUT_MS),
        ..a
    };
    let got = req(&db, &who("s1"), &longer, T0 + 2);
    assert!(
        !got.folded,
        "a longer timeout folded into the shorter request"
    );
    assert_eq!(got.row.ask.timeout_ms, Some(MAX_TIMEOUT_MS));
}

#[test]
fn a_full_topic_drops_output_and_its_number_shows_the_gap() {
    let db = Db::open_in_memory().unwrap();
    let id = req(&db, &who("s1"), &ask(&["make"], None), T0).row.id;
    try_begin(&db, id, None, "app", T0).unwrap();
    let mut dropped = None;
    for i in 0..400 {
        let (seq, n) = db
            .write_txn("t", move |c, m| {
                output(c, m, id, "app", &vec![b'x'; MAX_CHUNK_BYTES], T0 + 1)
            })
            .unwrap();
        assert_eq!(n, i);
        if seq.is_none() {
            dropped = Some(n);
            break;
        }
    }
    let dropped = dropped.expect("an 8 MiB topic took 400 chunks of 47 KiB");
    // The run still finishes, and the end is recorded on the row.
    let done = try_finish(&db, id, "app", Outcome::Exited, Some(0), T0 + 2).unwrap();
    assert_eq!(done.state, ExecState::Finished);
    let out = db.read(move |c| output_of(c, id)).unwrap().unwrap();
    assert_eq!(out.chunks, dropped + 1, "the dropped chunk is counted");
}

#[test]
fn compaction_reaps_a_request_topic_s_expired_messages_with_no_group() {
    let db = Db::open_in_memory().unwrap();
    let id = req(&db, &who("s1"), &ask(&["make"], None), T0).row.id;
    db.write_txn("t", move |c, m| decline(c, m, id, "no", T0))
        .unwrap();
    assert_eq!(messages(&db, id).len(), 1);
    let report = db
        .write_txn("t", |c, m| {
            mq::compact(c, m, T0 + super::TOPIC_TTL_MS + 1, true)
        })
        .unwrap();
    assert!(report.messages_reaped >= 1);
    assert!(messages(&db, id).is_empty());
}

// ---- the notification and the index ------------------------------------------------------------

/// `claude/notify` as setup makes it, with a reader on it (a topic nobody reads is not written to).
fn notify_topic(db: &Db) {
    db.write_txn("t", |c, m| {
        mq::topic_create(c, m, crate::notify::TOPIC, &TopicSpec::default(), T0)?;
        mq::group_create(c, m, crate::notify::TOPIC, "g", mq::Start::FromStart, T0)
    })
    .unwrap();
}

fn notifications(db: &Db) -> Vec<mq::Delivered> {
    db.read(|c| mq::tail(c, crate::notify::TOPIC, 100, T0))
        .unwrap()
}

/// A request posts `exec-<id>` in its own transaction, with the requester and the reason and never
/// the argv; every way out of `pending` withdraws it; a fold posts nothing more.
#[test]
fn a_request_notifies_and_every_decision_withdraws_it() {
    let db = Db::open_in_memory().unwrap();
    notify_topic(&db);
    let secret = "--token=hunter2-not-for-a-banner";
    let a = req(&db, &who("s1"), &ask(&["make", secret], Some(pin(1))), T0).row;
    let posts = notifications(&db);
    assert_eq!(posts.len(), 1, "{posts:?}");
    assert_eq!(posts[0].kind, crate::notify::KIND_POST);
    assert_eq!(posts[0].payload["id"], format!("exec-{}", a.id));
    assert_eq!(posts[0].payload["session"], "s1");
    let body = posts[0].payload["body"].as_str().unwrap();
    assert!(
        body.contains("s1") && body.contains("run the gate the sandbox cannot"),
        "{body}"
    );
    assert!(
        !posts[0].payload.to_string().contains("hunter2"),
        "argv leaked into {posts:?}"
    );
    assert!(!body.contains("make"), "{body}");
    // The same request again folds: no second notification.
    req(
        &db,
        &who("s1"),
        &ask(&["make", secret], Some(pin(1))),
        T0 + 1,
    );
    assert_eq!(notifications(&db).len(), 1);

    let withdrawn = |db: &Db, id: i64| {
        notifications(db).iter().any(|d| {
            d.kind == crate::notify::KIND_WITHDRAW && d.payload["id"] == format!("exec-{id}")
        })
    };
    assert!(!withdrawn(&db, a.id));
    db.write_txn("t", move |c, m| decline(c, m, a.id, "ask for less", T0 + 2))
        .unwrap();
    assert!(withdrawn(&db, a.id), "decline left the notification up");

    let b = req(&db, &who("s1"), &ask(&["b"], Some(pin(1))), T0 + 3).row;
    db.write_txn("t", move |c, m| {
        refuse(c, m, b.id, RefuseReason::TreeChanged, T0 + 4)
    })
    .unwrap();
    assert!(withdrawn(&db, b.id), "refusal left the notification up");

    let c_ = req(&db, &who("s1"), &ask(&["c"], Some(pin(1))), T0 + 5).row;
    try_begin(&db, c_.id, Some(pin(1)), "r", T0 + 6).unwrap();
    assert!(withdrawn(&db, c_.id), "a run left the notification up");
    let before = notifications(&db).len();
    try_finish(&db, c_.id, "r", Outcome::Exited, Some(0), T0 + 7).unwrap();
    assert_eq!(
        notifications(&db).len(),
        before,
        "finishing a run touched the notification"
    );

    let d = req(&db, &who("s1"), &ask(&["d"], Some(pin(1))), T0 + 8).row;
    // Expired lazily by the next call after its time.
    db.write_txn("t", |c, m| {
        list(c, m, Filter::default(), None, T0 + 8 + EXPIRES_AFTER_MS)
    })
    .unwrap();
    assert_eq!(get_row(&db, d.id).state, ExecState::Expired);
    assert!(withdrawn(&db, d.id), "expiry left the notification up");
}

fn get_row(db: &Db, id: i64) -> super::ExecRow {
    db.read(move |c| get(c, id)).unwrap().unwrap()
}

/// With no `claude/notify` at all (setup never ran) a request is still made, and decided.
#[test]
fn a_request_is_made_without_a_notification_topic() {
    let db = Db::open_in_memory().unwrap();
    let a = req(&db, &who("s1"), &ask(&["x"], None), T0).row;
    db.write_txn("t", move |c, m| decline(c, m, a.id, "no", T0 + 1))
        .unwrap();
}

/// The index carries one `exec.changed {id, state}` per request and per move, to the operator's
/// group only, with no argv; it is written only while a group reads it.
#[test]
fn the_index_announces_each_request_and_move_to_its_group() {
    let db = Db::open_in_memory().unwrap();
    // Nobody reading: nothing is written, and the topic does not even exist yet.
    req(&db, &who("s0"), &ask(&["quiet"], None), T0);
    db.write_txn("t", |c, m| {
        super::index_group_create(c, m, "code-factory", mq::Start::FromNow, T0)
    })
    .unwrap();
    let a = req(
        &db,
        &who("s1"),
        &ask(&["make", "secret-arg"], Some(pin(1))),
        T0 + 1,
    )
    .row;
    try_begin(&db, a.id, Some(pin(1)), "r", T0 + 2).unwrap();
    try_finish(&db, a.id, "r", Outcome::Exited, Some(0), T0 + 3).unwrap();
    let got = db
        .write_txn("t", |c, m| {
            super::index_poll(c, m, "code-factory", 100, None, T0 + 4)
        })
        .unwrap();
    let states: Vec<(String, String)> = got
        .iter()
        .map(|d| {
            assert_eq!(d.kind, super::INDEX_KIND);
            assert!(!d.payload.to_string().contains("secret-arg"), "{d:?}");
            (
                d.payload["id"].as_str().unwrap().to_owned(),
                d.payload["state"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let id = format!("exec-{}", a.id);
    assert_eq!(
        states,
        vec![
            (id.clone(), "pending".to_owned()),
            (id.clone(), "running".to_owned()),
            (id, "finished".to_owned()),
        ]
    );
    let seq = got.last().unwrap().seq;
    db.write_txn("t", move |c, m| {
        super::index_ack(c, m, "code-factory", seq, T0 + 5)
    })
    .unwrap();
    assert!(db
        .write_txn("t", |c, m| super::index_poll(
            c,
            m,
            "code-factory",
            100,
            None,
            T0 + 5
        ))
        .unwrap()
        .is_empty());
    // The public queue still refuses it to everyone: the operator's way in is `jkb-api`'s.
    let e = db
        .write_txn("t", |c, m| {
            mq::group_create(c, m, super::INDEX_TOPIC, "x", mq::Start::FromNow, T0)
        })
        .unwrap_err();
    assert!(matches!(e, Error::Queue(QueueError::Invalid { .. })), "{e}");
    assert!(db
        .write_txn("t", |c, m| super::index_group_delete(c, m, "code-factory"))
        .unwrap());
}

/// A `claude/notify` that cannot take another message — filled by anyone holding `Hook`, or by a
/// stalled notifier — stops nothing: a request is made, declined, expired lazily, and expired by its
/// session's end, each committed, with the notification simply not sent.
#[test]
fn a_full_notification_topic_stops_no_request_decision_or_expiry() {
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| {
        let spec = TopicSpec {
            max_messages: 1,
            ..TopicSpec::default()
        };
        mq::topic_create(c, m, crate::notify::TOPIC, &spec, T0)?;
        mq::group_create(
            c,
            m,
            crate::notify::TOPIC,
            "stalled",
            mq::Start::FromStart,
            T0,
        )?;
        mq::send(
            c,
            m,
            crate::notify::TOPIC,
            &Draft {
                key: "k".to_owned(),
                kind: "filler".to_owned(),
                payload: serde_json::json!({}),
                ttl_ms: None,
                producer: "p".to_owned(),
            },
            T0,
        )
    })
    .unwrap();
    let a = req(&db, &who("s1"), &ask(&["a"], None), T0).row;
    db.write_txn("t", move |c, m| decline(c, m, a.id, "no", T0 + 1))
        .unwrap();
    assert_eq!(get_row(&db, a.id).state, ExecState::Declined);
    let b = req(&db, &who("s1"), &ask(&["b"], None), T0 + 2).row;
    db.write_txn("t", |c, m| {
        list(c, m, Filter::default(), None, T0 + 2 + EXPIRES_AFTER_MS)
    })
    .unwrap();
    assert_eq!(get_row(&db, b.id).state, ExecState::Expired);
    let t = T0 + 3 + EXPIRES_AFTER_MS;
    let c_ = req(&db, &who("s2"), &ask(&["c"], None), t).row;
    db.write_txn("t", move |c, m| {
        let p = Process {
            session: "s2",
            pid: "10",
            instance: "h",
        };
        claude_session::started(c, m, &p, "/w", "startup", t)?;
        claude_session::ended(c, m, &p, "exit", t + 1)?;
        expire_if_ended(c, m, "s2", t + 1)
    })
    .unwrap();
    assert_eq!(get_row(&db, c_.id).state, ExecState::Expired);
    assert_eq!(
        notifications(&db).len(),
        1,
        "only the filler: nothing more fitted"
    );
}

/// Newest first, a page at a time down from the newest id: what the operator's history reads, so a
/// long history shows its newest requests rather than its oldest.
#[test]
fn a_list_reads_newest_first_down_from_its_cursor() {
    let db = Db::open_in_memory().unwrap();
    let ids: Vec<i64> = (0..super::PAGE + 5)
        .map(|n| {
            req(&db, &who("s"), &ask(&[&format!("a{n}")], None), T0)
                .row
                .id
        })
        .collect();
    let newest = Filter {
        newest_first: true,
        ..Filter::default()
    };
    let (page, next) = db
        .write_txn("t", move |c, m| list(c, m, newest, None, T0))
        .unwrap();
    assert_eq!(page.len(), super::PAGE);
    assert_eq!(page[0].id, *ids.last().unwrap());
    assert!(page.windows(2).all(|w| w[0].id > w[1].id));
    let (rest, more) = db
        .write_txn("t", move |c, m| list(c, m, newest, next, T0))
        .unwrap();
    assert_eq!(
        rest.iter().map(|r| r.id).collect::<Vec<_>>(),
        ids[..5].iter().rev().copied().collect::<Vec<_>>()
    );
    assert_eq!(more, None);
}

// ---------------------------------------------------------------------------------------------
// Warning lines and the result message
// ---------------------------------------------------------------------------------------------

fn running(db: &Db, argv: &str) -> i64 {
    let id = req(db, &who("s1"), &ask(&[argv], None), T0).row.id;
    assert!(matches!(
        try_begin(db, id, None, "app", T0 + 1).unwrap(),
        Begun::Running(_)
    ));
    id
}

fn chunk(db: &Db, id: i64, bytes: &[u8]) {
    let bytes = bytes.to_vec();
    db.write_txn("t", move |c, m| output(c, m, id, "app", &bytes, T0 + 2))
        .unwrap();
}

fn end_with(db: &Db, id: i64, tail: &[u8], total: i64) -> super::Output {
    let tail = tail.to_vec();
    db.write_txn("t", move |c, m| {
        finish(
            c,
            m,
            id,
            &Finished {
                runner: "app",
                outcome: Outcome::Exited,
                exit_status: Some(0),
                tail: &tail,
                total_bytes: total,
                log_path: Some("/logs/exec.log"),
            },
            T0 + 3,
        )
    })
    .unwrap();
    db.read(move |c| output_of(c, id)).unwrap().unwrap()
}

#[test]
fn warnings_are_collected_from_the_chunks_as_they_arrive() {
    let db = Db::open_in_memory().unwrap();
    let id = running(&db, "land");
    chunk(&db, id, b"compiling\nwarn");
    chunk(&db, id, b"ing: 2 tasks are unplanned\n");
    // Pushed far out of the tail by later output, the early warning is still kept.
    let filler = vec![b'.'; MAX_CHUNK_BYTES];
    for _ in 0..7 {
        chunk(&db, id, &filler);
    }
    chunk(
        &db,
        id,
        b"\n\x1b[33mwarning:\x1b[0m late\nwarning: no newline",
    );
    let total = i64::try_from(MAX_CHUNK_BYTES * 7).unwrap() + 120;
    let out = end_with(&db, id, b"tail without warnings", total);
    assert_eq!(
        out.warnings,
        vec![
            "warning: 2 tasks are unplanned".to_owned(),
            "warning:\u{1b}[0m late".to_owned(),
            "warning: no newline".to_owned(),
        ]
    );
    assert_eq!(out.warnings_dropped, 0);
    assert!(
        out.partial(),
        "fewer bytes were streamed than the run produced"
    );
}

#[test]
fn the_tail_is_scanned_when_no_chunk_was_streamed() {
    let db = Db::open_in_memory().unwrap();
    let id = running(&db, "quiet");
    let out = end_with(&db, id, b"ok\nwarning: from the tail\n", 26);
    assert_eq!(out.warnings, vec!["warning: from the tail".to_owned()]);
    assert!(!out.partial());
    let cut = running(&db, "loud");
    let out = end_with(&db, cut, b"warning: seen\n", 1_000_000);
    assert!(out.partial(), "a tail shorter than the output");
}

#[test]
fn past_fifty_warnings_the_rest_are_counted() {
    let db = Db::open_in_memory().unwrap();
    let id = running(&db, "noisy");
    let mut text = Vec::new();
    for n in 0..73 {
        text.extend_from_slice(format!("warning: {n}\n").as_bytes());
    }
    chunk(&db, id, &text);
    let out = end_with(&db, id, b"", i64::try_from(text.len()).unwrap());
    assert_eq!(out.warnings.len(), super::warnings::MAX_WARNINGS);
    assert_eq!(out.warnings[49], "warning: 49");
    assert_eq!(out.warnings_dropped, 23);
    assert!(!out.partial());
}

fn delivery() -> crate::exec_delivery::Delivery {
    crate::exec_delivery::Delivery::default()
}

#[test]
fn the_message_says_what_became_of_the_request() {
    let db = Db::open_in_memory().unwrap();
    let id = running(&db, "land");
    chunk(&db, id, b"warning: 2 tasks are unplanned\n");
    let out = end_with(&db, id, b"", 31);
    let r = row(&db, id);
    assert_eq!(
        super::delivery_text(&r, Some(&out), &delivery()),
        format!(
            "[jkb run request] exec-{id} finished exit 0: run the gate the sandbox cannot\n\
             filed by implementer · argv: land · log: /logs/exec.log\n\
             warning: 2 tasks are unplanned\n\
             {}",
            super::NOT_AN_INSTRUCTION
        )
    );
    let sub = crate::exec_delivery::Delivery {
        agent_id: Some("a1b2".into()),
        ..delivery()
    };
    assert!(
        super::delivery_text(&r, Some(&out), &sub).contains("filed by implementer (a1b2) · argv")
    );
    let mut main = r.clone();
    main.requester.agent_type = None;
    assert!(super::delivery_text(&main, None, &delivery()).contains("filed by the main agent ·"));

    let words = |f: &dyn Fn(&mut super::ExecRow)| {
        let mut x = r.clone();
        f(&mut x);
        let text = super::delivery_text(&x, None, &delivery());
        text.lines().next().unwrap().to_owned()
    };
    let head = format!("[jkb run request] exec-{id}");
    let why = ": run the gate the sandbox cannot";
    assert_eq!(
        words(&|x| {
            x.outcome = Some(Outcome::Signalled);
            x.exit_status = Some(9);
        }),
        format!("{head} finished signal 9{why}")
    );
    assert_eq!(
        words(&|x| x.outcome = Some(Outcome::TimedOut)),
        format!("{head} timed out{why}")
    );
    assert_eq!(
        words(&|x| x.outcome = Some(Outcome::Interrupted)),
        format!("{head} interrupted{why}")
    );
    assert_eq!(
        words(&|x| {
            x.state = ExecState::Declined;
            x.note = Some("ask for the gate\nonly".into());
        }),
        format!("{head} declined: ask for the gate\\u{{000a}}only{why}")
    );
    for (reason, said) in [
        (RefuseReason::TreeChanged, super::TREE_CHANGED_WORDS),
        (RefuseReason::AuditRefused, "audit refused"),
        (RefuseReason::DirGone, "directory gone"),
    ] {
        assert_eq!(
            words(&|x| {
                x.state = ExecState::Refused;
                x.refuse_reason = Some(reason);
            }),
            format!("{head} refused: {said}{why}")
        );
    }
}

#[test]
fn the_message_names_each_expiry_by_its_reason() {
    let db = Db::open_in_memory().unwrap();
    let id = req(&db, &who("s1"), &ask(&["land"], None), T0).row.id;
    let r = row(&db, id);
    let words = |f: &dyn Fn(&mut super::ExecRow)| {
        let mut x = r.clone();
        f(&mut x);
        let text = super::delivery_text(&x, None, &delivery());
        text.lines().next().unwrap().to_owned()
    };
    let head = format!("[jkb run request] exec-{id}");
    let why = ": run the gate the sandbox cannot";
    // Each expiry's words are its reason's, whatever its note says: a note that reads like another
    // reason's changes nothing.
    for (reason, note, said) in [
        (
            ExpireReason::Unanswered,
            "the session ended",
            "expired: unanswered for a day",
        ),
        (
            ExpireReason::SessionEnded,
            "nobody answered",
            "expired: your session ended",
        ),
        (
            ExpireReason::Withdrawn,
            "session ended",
            "expired: you withdrew it",
        ),
        (
            ExpireReason::Superseded,
            "superseded by exec-41",
            "expired: superseded by exec-41 (you asked again)",
        ),
        (
            ExpireReason::Superseded,
            "session ended",
            "expired: superseded (you asked again)",
        ),
    ] {
        assert_eq!(
            words(&|x| {
                x.state = ExecState::Expired;
                x.expire_reason = Some(reason);
                x.note = Some(note.into());
            }),
            format!("{head} {said}{why}"),
            "{reason:?}"
        );
    }
    // Four reasons, four sets of words.
    let said: std::collections::HashSet<String> = ExpireReason::ALL
        .iter()
        .map(|reason| {
            words(&|x| {
                x.state = ExecState::Expired;
                x.expire_reason = Some(*reason);
                x.note = None;
            })
        })
        .collect();
    assert_eq!(said.len(), ExpireReason::ALL.len());
}

#[test]
fn the_message_escapes_what_a_program_printed_and_stays_under_its_cap() {
    let db = Db::open_in_memory().unwrap();
    let id = running(&db, "x");
    let mut text = b"warning: \x1b]0;title\x07 \xe2\x80\xae evil\n".to_vec();
    for n in 0..49 {
        text.extend_from_slice(format!("warning: {n} {}\n", "w".repeat(900)).as_bytes());
    }
    chunk(&db, id, &text);
    let out = end_with(&db, id, b"", i64::try_from(text.len()).unwrap() + 10);
    let msg = super::delivery_text(&row(&db, id), Some(&out), &delivery());
    assert!(msg.len() <= super::DELIVERY_TEXT_MAX_BYTES, "{}", msg.len());
    assert!(msg.contains("warning: \\u{001b}]0;title\\u{0007} \\u{202e} evil"));
    assert!(!msg.contains('\u{1b}') && !msg.contains('\u{202e}'));
    assert!(msg.ends_with(super::NOT_AN_INSTRUCTION));
    let closing = msg.lines().rev().nth(1).unwrap();
    assert!(
        closing.starts_with("(+") && closing.contains("more warning lines; output reached jkb only in part; more warnings may be in /logs/exec.log)"),
        "{closing}"
    );
    let shown = msg.lines().filter(|l| l.starts_with("warning:")).count();
    let more: usize = closing[2..closing.find(' ').unwrap()].parse().unwrap();
    assert_eq!(shown + more, 50, "every warning is shown or counted");
}

/// The live case: `exec/requests` made by a release whose TTL was one day must not refuse the
/// groups of a release whose TTL is longer. Every group creation on it — the forwarder's and the
/// operator's — once failed with `topic_conflict`, and the forwarder died at start.
#[test]
fn the_index_takes_a_group_over_a_topic_made_with_the_old_one_day_ttl() {
    const DAY: i64 = 24 * 60 * 60 * 1000;
    let db = Db::open_in_memory().unwrap();
    let old = TopicSpec {
        default_ttl_ms: Some(DAY),
        ..super::index_spec()
    };
    assert_ne!(
        old,
        super::index_spec(),
        "the old spec must differ from today's"
    );
    db.write_txn("t", move |c, m| {
        mq::topic_create_reserved(c, m, super::INDEX_TOPIC, &old, T0)?;
        mq::group_create_reserved(
            c,
            m,
            super::INDEX_TOPIC,
            "forwarder",
            mq::Start::FromNow,
            T0,
        )
    })
    .unwrap();
    let created = db
        .write_txn("t", |c, m| {
            super::index_group_create(c, m, "code-factory", mq::Start::FromNow, T0 + 1)
        })
        .unwrap();
    assert_eq!(created, mq::Created::New);
    let again = db
        .write_txn("t", |c, m| {
            super::index_group_create(c, m, "forwarder", mq::Start::FromNow, T0 + 2)
        })
        .unwrap();
    assert_eq!(again, mq::Created::Existing);
    let (ttl, groups) = db
        .read(|c| {
            let ttl: Option<i64> = c.query_row(
                "SELECT default_ttl_ms FROM mq_topics WHERE name = ?1",
                [super::INDEX_TOPIC],
                |r| r.get(0),
            )?;
            Ok((ttl, mq::group_count_reserved(c, super::INDEX_TOPIC)?))
        })
        .unwrap();
    assert_eq!(ttl, Some(super::TOPIC_TTL_MS));
    assert_eq!(groups, 2);
}

/// The session that asked withdraws its own pending request: it expires (`withdrawn`), its
/// notification goes, its result becomes due to the session, and the move is changelogged. Another
/// session cannot see it to withdraw it, and a request already out of `pending` is stale.
#[test]
fn the_session_that_asked_withdraws_its_pending_request() {
    let db = Db::open_in_memory().unwrap();
    notify_topic(&db);
    let id = req(&db, &who("s1"), &ask(&["make"], Some(pin(1))), T0)
        .row
        .id;
    let due = |db: &Db, now: i64| {
        db.read(move |c| crate::exec_delivery::any_for_hook(c, "s1", None, now))
            .unwrap()
    };
    assert!(!due(&db, T0), "a pending request has no result yet");

    let e = db
        .write_txn("t", move |c, m| withdraw(c, m, id, "s2", T0 + 1))
        .unwrap_err();
    assert!(
        matches!(e, Error::Types(jkb_types::Error::NotFound(_))),
        "another session withdrew it: {e:?}"
    );
    assert_eq!(row(&db, id).state, ExecState::Pending);

    let gone = db
        .write_txn("t", move |c, m| withdraw(c, m, id, "s1", T0 + 2))
        .unwrap();
    assert_eq!(gone.state, ExecState::Expired);
    assert_eq!(gone.expire_reason, Some(ExpireReason::Withdrawn));
    assert_eq!(gone.ended_at, Some(T0 + 2));
    assert_eq!(gone.note.as_deref(), Some(super::WITHDRAWN));
    assert!(
        notifications(&db).iter().any(|d| {
            d.kind == crate::notify::KIND_WITHDRAW && d.payload["id"] == format!("exec-{id}")
        }),
        "the withdrawal left the notification up"
    );
    assert!(due(&db, T0 + 3), "the session is not told");
    assert_eq!(
        messages(&db, id).last().unwrap().1["state"],
        "expired",
        "a waiter is not told"
    );
    let logged: Vec<String> = db
        .read(move |c| {
            Ok(c.prepare(
                "SELECT after FROM changelog WHERE entity_type = 'exec_requests' \
                   AND entity_id = ?1 AND op = 'update'",
            )?
            .query_map([id.to_string()], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
        })
        .unwrap();
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert!(
        logged[0].contains("\"expire_reason\":\"withdrawn\""),
        "{logged:?}"
    );

    // Expired already: stale, and unchanged.
    let again = db
        .write_txn("t", move |c, m| withdraw(c, m, id, "s1", T0 + 4))
        .unwrap_err();
    assert!(is_stale(&again), "{again:?}");
    assert_eq!(row(&db, id).ended_at, Some(T0 + 2));
}

#[test]
fn a_request_out_of_pending_is_not_withdrawn() {
    let db = Db::open_in_memory().unwrap();
    let running = req(&db, &who("s1"), &ask(&["a"], None), T0).row.id;
    try_begin(&db, running, None, "app", T0 + 1).unwrap();
    let finished = req(&db, &who("s1"), &ask(&["b"], None), T0).row.id;
    try_begin(&db, finished, None, "app", T0 + 1).unwrap();
    try_finish(&db, finished, "app", Outcome::Exited, Some(0), T0 + 2).unwrap();
    let declined = req(&db, &who("s1"), &ask(&["c"], None), T0).row.id;
    db.write_txn("t", move |c, m| decline(c, m, declined, "no", T0 + 1))
        .unwrap();
    for id in [running, finished, declined] {
        let before = row(&db, id);
        let e = db
            .write_txn("t", move |c, m| withdraw(c, m, id, "s1", T0 + 10))
            .unwrap_err();
        assert!(is_stale(&e), "exec-{id}: {e:?}");
        assert_eq!(row(&db, id), before, "exec-{id} changed");
    }
    // One past its expiry is expired by the withdrawal's own settle, and so not withdrawn: it is
    // refused as stale, saying so.
    let lapsed = req(&db, &who("s3"), &ask(&["d"], None), T0).row.id;
    let e = db
        .write_txn("t", move |c, m| {
            withdraw(c, m, lapsed, "s3", T0 + EXPIRES_AFTER_MS)
        })
        .unwrap_err();
    assert!(is_stale(&e) && e.to_string().contains("expired"), "{e:?}");
}

/// A re-ask of the same command, from the same session, with a new pin or timeout supersedes the
/// pending request it replaces; the same pin folds and supersedes nothing; another session, argv,
/// directory, side or target leaves it alone, and so does a request already running.
#[test]
fn a_re_ask_with_a_new_pin_or_timeout_supersedes_the_old_request() {
    let db = Db::open_in_memory().unwrap();
    notify_topic(&db);
    // Under the repos mount, so the same directory is one the host reaches from either side.
    let ask = |argv: &[&str], p: Option<TreePin>| Ask {
        dir: format!("{}/repo", super::CONTAINER_REPOS),
        ..ask(argv, p)
    };
    let a = ask(&["git", "push"], Some(pin(1)));
    let old = req(&db, &who("s1"), &a, T0).row.id;
    let same = req(&db, &who("s1"), &a, T0 + 1);
    assert!(same.folded);
    assert_eq!(row(&db, old).state, ExecState::Pending, "a fold superseded");

    // Not this request's re-ask: each leaves it pending.
    let others = [
        (who("s2"), ask(&["git", "push"], Some(pin(2)))),
        (who("s1"), ask(&["git", "push", "--tags"], Some(pin(2)))),
        (
            who("s1"),
            Ask {
                dir: "/w/other".to_owned(),
                ..ask(&["git", "push"], Some(pin(2)))
            },
        ),
        (
            who("s1"),
            Ask {
                target: ExecTarget::Container,
                ..ask(&["git", "push"], Some(pin(2)))
            },
        ),
        (
            who("s1"),
            Ask {
                dir_side: ExecTarget::Container,
                ..ask(&["git", "push"], Some(pin(2)))
            },
        ),
    ];
    for (r, x) in &others {
        let got = req(&db, r, x, T0 + 2);
        assert!(!got.folded);
        assert_eq!(
            row(&db, old).state,
            ExecState::Pending,
            "{x:?} from {} superseded it",
            r.session
        );
    }

    let new = req(
        &db,
        &who("s1"),
        &ask(&["git", "push"], Some(pin(2))),
        T0 + 3,
    )
    .row;
    let was = row(&db, old);
    assert_eq!(was.state, ExecState::Expired);
    assert_eq!(was.expire_reason, Some(ExpireReason::Superseded));
    assert_eq!(was.ended_at, Some(T0 + 3));
    assert_eq!(was.note, Some(format!("superseded by {}", new.wire_id())));
    assert_eq!(super::superseded_by(&was), Some(new.wire_id().as_str()));
    assert_eq!(new.state, ExecState::Pending);
    assert!(
        notifications(&db).iter().any(|d| {
            d.kind == crate::notify::KIND_WITHDRAW && d.payload["id"] == format!("exec-{old}")
        }),
        "the superseded request's notification stayed up"
    );
    assert!(
        super::delivery_text(&was, None, &delivery()).contains(&format!(
            "expired: superseded by {} (you asked again)",
            new.wire_id()
        ))
    );

    // A different timeout alone supersedes.
    let longer = Ask {
        timeout_ms: Some(MAX_TIMEOUT_MS),
        ..ask(&["git", "push"], Some(pin(2)))
    };
    let newer = req(&db, &who("s1"), &longer, T0 + 4).row;
    assert_eq!(
        row(&db, new.id).expire_reason,
        Some(ExpireReason::Superseded)
    );
    assert_eq!(newer.state, ExecState::Pending);

    // A running request is never superseded.
    try_begin(&db, newer.id, Some(pin(2)), "app", T0 + 5).unwrap();
    req(
        &db,
        &who("s1"),
        &ask(&["git", "push"], Some(pin(3))),
        T0 + 6,
    );
    assert_eq!(row(&db, newer.id).state, ExecState::Running);
}

/// Every way a request expires names its reason, and each reason is its own writer's.
#[test]
fn every_expiry_names_its_reason() {
    let db = Db::open_in_memory().unwrap();
    let unanswered = req(&db, &who("s1"), &ask(&["a"], None), T0).row.id;
    let withdrawn = req(&db, &who("s1"), &ask(&["b"], None), T0).row.id;
    let superseded = req(&db, &who("s1"), &ask(&["c"], None), T0).row.id;
    let ended = req(&db, &who("s2"), &ask(&["d"], None), T0).row.id;
    db.write_txn("t", move |c, m| withdraw(c, m, withdrawn, "s1", T0 + 1))
        .unwrap();
    req(&db, &who("s1"), &ask(&["c"], Some(pin(1))), T0 + 1);
    db.write_txn("t", |c, m| expire_session(c, m, "s2", T0 + 1))
        .unwrap();
    db.write_txn("t", |c, m| {
        list(c, m, Filter::default(), None, T0 + EXPIRES_AFTER_MS)
    })
    .unwrap();
    for (id, reason) in [
        (unanswered, ExpireReason::Unanswered),
        (withdrawn, ExpireReason::Withdrawn),
        (superseded, ExpireReason::Superseded),
        (ended, ExpireReason::SessionEnded),
    ] {
        let r = row(&db, id);
        assert_eq!(r.state, ExecState::Expired, "exec-{id}");
        assert_eq!(r.expire_reason, Some(reason), "exec-{id}");
    }
    let unreasoned: i64 = db
        .read(|c| {
            Ok(c.query_row(
                "SELECT count(*) FROM exec_requests WHERE state = 'expired' \
                   AND expire_reason IS NULL",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(unreasoned, 0);
}

/// The schema holds a reason to `expired` only one way; the other — every expiry names one — is
/// held by its writers, so every statement here that expires a request sets the reason with it.
#[test]
fn every_statement_that_expires_a_request_sets_its_reason() {
    let mut writers = 0;
    for (file, src) in [
        ("exec.rs", include_str!("../exec.rs")),
        ("exec/land.rs", include_str!("land.rs")),
    ] {
        for statement in src.split("UPDATE exec_requests").skip(1) {
            let statement = statement.split('"').next().unwrap_or("");
            if statement.contains("state = 'expired'") {
                writers += 1;
                assert!(
                    statement.contains("expire_reason = '"),
                    "{file}: an expiry without its reason: UPDATE exec_requests{statement}"
                );
            }
        }
    }
    assert_eq!(writers, ExpireReason::ALL.len(), "one statement per reason");
}

#[test]
fn the_schema_holds_an_expiry_reason_to_an_expired_request() {
    let db = Db::open_in_memory().unwrap();
    let id = req(&db, &who("s1"), &ask(&["make"], None), T0).row.id;
    for sql in [
        "UPDATE exec_requests SET expire_reason = 'withdrawn' WHERE id = ?1",
        "UPDATE exec_requests SET state = 'expired', ended_at = 1, expire_reason = 'tired' \
         WHERE id = ?1",
    ] {
        let e = db
            .write_txn("t", move |c, _| Ok(c.execute(sql, [id])?))
            .unwrap_err();
        assert!(e.to_string().contains("CHECK"), "{sql}: {e}");
    }
}
