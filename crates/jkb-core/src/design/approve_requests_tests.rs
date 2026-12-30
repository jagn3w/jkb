//! [`exec::decline_approved`]: once a span is approved, the pending `jkb design approve` requests
//! for it are declined with [`exec::APPROVED_IN_DESIGN`], the notification withdrawn and the
//! requester told — and nothing else is touched. `jkb-api` runs it in its own transaction after an
//! operator's approval has committed (`designs::approve_then_end_requests`); these tests do the same.

use super::lookup::{approve_command, ApproveCommand};
use super::{add_span, approve, create, read, Approver, Reviewer};
use crate::exec::{self, Ask, ExecState, ExecTarget, Requester};
use crate::mq::{self, TopicSpec};
use crate::{exec_delivery, Db};

const T0: i64 = 1_800_000_000_000;

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|s| (*s).to_owned()).collect()
}

/// A design with two spans naming the operator: `(design, first span, second span)`.
fn two_spans(db: &Db) -> (String, String, String) {
    db.write_txn("t", move |c, m| {
        let d = create(
            c,
            m,
            "jkb",
            "Factory",
            "Alpha words here. Beta words there.",
            &crate::design::Author::operator(),
        )?
        .uid;
        let base = read(c, &d)?.version.token();
        let r = Reviewer::Operator;
        let a = add_span(
            c,
            m,
            &d,
            &base,
            "Alpha words here.",
            None,
            r,
            &crate::design::Author::operator(),
        )?;
        let base = a.version.token();
        let b = add_span(
            c,
            m,
            &d,
            &base,
            "Beta words there.",
            None,
            r,
            &crate::design::Author::operator(),
        )?;
        Ok((d, a.span.unwrap(), b.span.unwrap()))
    })
    .unwrap()
}

fn token(db: &Db, design: &str) -> String {
    let d = design.to_owned();
    db.read(move |c| read(c, &d)).unwrap().version.token()
}

/// `claude/notify` with a reader on it, so a request posts its notification.
fn notify_topic(db: &Db) {
    db.write_txn("t", |c, m| {
        mq::topic_create(c, m, crate::notify::TOPIC, &TopicSpec::default(), T0)?;
        mq::group_create(c, m, crate::notify::TOPIC, "g", mq::Start::FromStart, T0)
    })
    .unwrap();
}

fn withdrawn(db: &Db, id: i64) -> bool {
    db.read(|c| mq::tail(c, crate::notify::TOPIC, 100, T0))
        .unwrap()
        .iter()
        .any(|d| d.kind == crate::notify::KIND_WITHDRAW && d.payload["id"] == exec::wire_id(id))
}

/// A pending request of session `s1` for `argv`, made at `at`.
fn ask_at(db: &Db, words: &[String], at: i64) -> i64 {
    let r = Requester {
        session: "s1".to_owned(),
        agent_type: Some("implementer".to_owned()),
        agent_id: None,
        role: "implementer".to_owned(),
        task: None,
    };
    let a = Ask {
        target: ExecTarget::Host,
        dir: "/w/repo".to_owned(),
        dir_side: ExecTarget::Host,
        argv: words.to_vec(),
        reason: "approve the passage".to_owned(),
        pin: None,
        timeout_ms: None,
    };
    db.write_txn("t", move |c, m| exec::request(c, m, &r, &a, at))
        .unwrap()
        .row
        .id
}

fn ask(db: &Db, words: &[String]) -> i64 {
    ask_at(db, words, T0)
}

fn approve_cmd(span: &str, base: &str) -> Vec<String> {
    argv(&["jkb", "design", "approve", span, "--base", base])
}

/// `span` approved by the operator at the version read now.
fn approve_now(db: &Db, design: &str, span: &str) {
    let (span, base) = (span.to_owned(), token(db, design));
    db.write_txn("operator", move |c, m| {
        approve(c, m, &span, &base, &Approver::Operator)
    })
    .unwrap();
}

/// [`exec::decline_approved`] for `span` at `now`, in its own transaction.
fn end(db: &Db, span: &str, now: i64) -> Vec<i64> {
    let span = span.to_owned();
    db.write_txn("operator", move |c, m| {
        exec::decline_approved(c, m, &span, now)
    })
    .unwrap()
}

fn row(db: &Db, id: i64) -> exec::ExecRow {
    db.read(move |c| exec::get(c, id)).unwrap().unwrap()
}

fn exec_entries(db: &Db) -> i64 {
    db.read(|c| {
        Ok(c.query_row(
            "SELECT count(*) FROM changelog WHERE entity_type = 'exec_requests'",
            [],
            |r| r.get(0),
        )?)
    })
    .unwrap()
}

#[test]
fn an_approved_span_declines_the_pending_request_for_it() {
    let db = Db::open_in_memory().unwrap();
    notify_topic(&db);
    let (d, a, _) = two_spans(&db);
    let id = ask(&db, &approve_cmd(&a, &token(&db, &d)));
    assert!(!withdrawn(&db, id));

    approve_now(&db, &d, &a);
    assert_eq!(end(&db, &a, T0 + 10), vec![id]);

    let r = row(&db, id);
    assert_eq!(r.state, ExecState::Declined);
    assert_eq!(r.note.as_deref(), Some(exec::APPROVED_IN_DESIGN));
    assert_eq!(r.ended_at, Some(T0 + 10));
    assert!(withdrawn(&db, id), "the notification stayed up");
    let actor: String = db
        .read(move |c| {
            Ok(c.query_row(
                "SELECT actor FROM changelog WHERE entity_type = 'exec_requests' \
                 AND entity_id = ?1 ORDER BY id DESC LIMIT 1",
                [id.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(actor, "operator");
    // The requester is told through its result, like any decline.
    let taken = db
        .write_txn("t", |c, m| {
            exec_delivery::take_for_hook(c, m, "s1", None, T0 + 11)
        })
        .unwrap();
    assert_eq!(taken.len(), 1, "{taken:?}");
    let text = taken[0].text();
    assert!(text.contains(exec::APPROVED_IN_DESIGN), "{text}");
}

#[test]
fn a_span_still_proposed_declines_nothing() {
    let db = Db::open_in_memory().unwrap();
    let (d, a, _) = two_spans(&db);
    let id = ask(&db, &approve_cmd(&a, &token(&db, &d)));
    assert!(end(&db, &a, T0 + 10).is_empty());
    assert!(end(&db, "span:0", T0 + 10).is_empty(), "no such span");
    assert_eq!(row(&db, id).state, ExecState::Pending);
}

#[test]
fn only_an_exact_request_for_the_approved_span_is_ended() {
    let db = Db::open_in_memory().unwrap();
    let (design, a, b) = two_spans(&db);
    let v = token(&db, &design);
    let other_span = ask(&db, &approve_cmd(&b, &v));
    let extra_flag = ask(
        &db,
        &argv(&["jkb", "design", "approve", &a, "--base", &v, "--db", "/x"]),
    );
    let other_command = ask(&db, &argv(&["jkb", "design", "stage", &a, "--base", &v]));
    let both_spans = ask(
        &db,
        &argv(&["jkb", "design", "approve", &a, &b, "--base", &v]),
    );
    let prefixed = ask(
        &db,
        &argv(&["env", "jkb", "design", "approve", &a, "--base", &v]),
    );
    let exact = ask(&db, &argv(&["jkb", "design", "approve", "--base", &v, &a]));

    approve_now(&db, &design, &a);
    assert_eq!(end(&db, &a, T0 + 10), vec![exact]);
    for id in [other_span, extra_flag, other_command, both_spans, prefixed] {
        let left = row(&db, id);
        assert_eq!(left.state, ExecState::Pending, "{:?}", left.ask.argv);
    }

    // A request naming several spans is not a command `jkb design approve` takes, so the grammar
    // never matches it — not even once every span it names is approved.
    approve_now(&db, &design, &b);
    assert_eq!(end(&db, &b, T0 + 10), vec![other_span]);
    for id in [extra_flag, other_command, both_spans, prefixed] {
        let left = row(&db, id);
        assert_eq!(left.state, ExecState::Pending, "{:?}", left.ask.argv);
    }
}

#[test]
fn a_running_request_is_left_to_finish() {
    let db = Db::open_in_memory().unwrap();
    let (d, a, _) = two_spans(&db);
    let id = ask(&db, &approve_cmd(&a, &token(&db, &d)));
    db.write_txn("operator", move |c, m| {
        exec::begin(c, m, id, None, None, "app", T0 + 1)
    })
    .unwrap();
    approve_now(&db, &d, &a);
    assert!(end(&db, &a, T0 + 10).is_empty());
    let r = row(&db, id);
    assert_eq!(r.state, ExecState::Running);
    assert_eq!(r.note, None);
}

/// Nothing matching, nothing written: an overdue request elsewhere is not expired by an approval
/// that answers no request, and an overdue one for the span is left to expire, not declined.
#[test]
fn no_match_writes_nothing_and_an_overdue_request_is_left_to_expire() {
    let db = Db::open_in_memory().unwrap();
    let (d, a, b) = two_spans(&db);
    let long_ago = T0 - exec::EXPIRES_AFTER_MS - 1;
    let overdue = ask_at(&db, &argv(&["make"]), long_ago);
    let mine = ask_at(&db, &approve_cmd(&a, &token(&db, &d)), long_ago);
    approve_now(&db, &d, &b);
    let before = exec_entries(&db);
    assert!(end(&db, &b, T0).is_empty());
    assert_eq!(
        exec_entries(&db),
        before,
        "an approval answering nothing wrote to exec_requests"
    );
    approve_now(&db, &d, &a);
    assert!(end(&db, &a, T0).is_empty());
    assert_eq!(exec_entries(&db), before);
    for id in [overdue, mine] {
        assert_eq!(
            row(&db, id).state,
            ExecState::Pending,
            "untouched, not declined"
        );
    }
}

const SPAN: &str = "span:18dee2eedfcec928c3f3e9";
const BASE: &str = "12.AbC_d-9";

#[test]
fn the_grammar_reads_jkb_design_approve() {
    let cmd = Some(ApproveCommand {
        span: SPAN.to_owned(),
        base: BASE.to_owned(),
    });
    for ok in [
        argv(&["jkb", "design", "approve", SPAN, "--base", BASE]),
        argv(&["jkb", "design", "approve", "--base", BASE, SPAN]),
        argv(&["jkb", "design", "approve", SPAN, &format!("--base={BASE}")]),
        argv(&[
            "/home/vscode/.cargo/bin/jkb",
            "design",
            "approve",
            SPAN,
            "--base",
            BASE,
        ]),
        argv(&[
            "/Users/me.x/.cargo/bin/jkb",
            "design",
            "approve",
            SPAN,
            "--base",
            BASE,
        ]),
    ] {
        assert_eq!(approve_command(&ok), cmd, "{ok:?}");
    }
}

/// Anything but exactly `jkb design approve <span> --base <version>` is not understood.
#[test]
fn the_grammar_refuses_everything_else() {
    for no in [
        argv(&[]),
        argv(&["jkb"]),
        argv(&["jkb", "design"]),
        argv(&["./jkb", "design", "approve", SPAN, "--base", BASE]),
        argv(&["/tmp/x/jkb", "design", "approve", SPAN, "--base", BASE]),
        argv(&[
            "/home/a/b/.cargo/bin/jkb",
            "design",
            "approve",
            SPAN,
            "--base",
            BASE,
        ]),
        argv(&[
            "/home//.cargo/bin/jkb",
            "design",
            "approve",
            SPAN,
            "--base",
            BASE,
        ]),
        argv(&[
            "env",
            "JKB_DB=/x",
            "jkb",
            "design",
            "approve",
            SPAN,
            "--base",
            BASE,
        ]),
        argv(&[
            "JKB_DB=/x",
            "jkb",
            "design",
            "approve",
            SPAN,
            "--base",
            BASE,
        ]),
        argv(&[
            "jkb", "--db", "/x", "design", "approve", SPAN, "--base", BASE,
        ]),
        argv(&[
            "jkb", "design", "approve", SPAN, "--base", BASE, "--db", "/x",
        ]),
        argv(&["jkb", "design", "approve", SPAN, SPAN, "--base", BASE]),
        argv(&["jkb", "design", "approve", SPAN]),
        argv(&["jkb", "design", "approve", "--base", BASE]),
        argv(&[
            "jkb", "design", "approve", SPAN, "--base", BASE, "--base", BASE,
        ]),
        argv(&["jkb", "design", "approve", SPAN, "--base"]),
        argv(&["jkb", "design", "approve", SPAN, "--base", "--find"]),
        argv(&["jkb", "design", "approve", SPAN, "--base="]),
        argv(&[
            "jkb", "design", "approve", "--find", "x", "--base", BASE, "design:d",
        ]),
        argv(&["jkb", "design", "approve", "--base", BASE, "--", SPAN]),
        argv(&["jkb", "design", "approve", "-b", BASE, SPAN]),
        argv(&["jkb", "design", "stage", SPAN, "--base", BASE]),
        argv(&["jkb", "task", "approve", SPAN, "--base", BASE]),
        argv(&["jkb", "design", "approve", "span:ABC", "--base", BASE]),
        argv(&["jkb", "design", "approve", "span:", "--base", BASE]),
        argv(&["jkb", "design", "approve", "design:d", "--base", BASE]),
        argv(&["jkb", "design", "approve", SPAN, "--base", "12"]),
        argv(&["jkb", "design", "approve", SPAN, "--base", ".abc"]),
        argv(&["jkb", "design", "approve", SPAN, "--base", "12."]),
        argv(&["jkb", "design", "approve", SPAN, "--base", "12.a.b"]),
        argv(&["jkb", "design", "approve", SPAN, "--base", "x2.ab"]),
        argv(&["jkb", "design", "approve", SPAN, "--base", "12.a+b"]),
    ] {
        assert_eq!(approve_command(&no), None, "{no:?}");
    }
}
