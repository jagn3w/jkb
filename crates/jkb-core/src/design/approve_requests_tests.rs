//! An operator's approval in Design ends the pending `jkb design approve` requests it answers, in
//! its own transaction: declined with [`exec::APPROVED_IN_DESIGN`], the notification withdrawn and
//! the requester told — and nothing else is touched.

use super::lookup::{approve_command, ApproveCommand};
use super::{add_span, approve, approve_selection, create, read, threads, Approver, Reviewer};
use crate::exec::{self, Ask, ExecState, ExecTarget, Requester};
use crate::mq::{self, TopicSpec};
use crate::{exec_delivery, Db};

const T0: i64 = 1_800_000_000_000;

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|s| (*s).to_owned()).collect()
}

/// A design with two spans naming `reviewer`: `(design, first span, second span)`.
fn two_spans(db: &Db, reviewer: Reviewer) -> (String, String, String) {
    db.write_txn("t", move |c, m| {
        let d = create(
            c,
            m,
            "jkb",
            "Factory",
            "Alpha words here. Beta words there.",
        )?
        .uid;
        let base = read(c, &d)?.version.token();
        let a = add_span(c, m, &d, &base, "Alpha words here.", None, reviewer)?;
        let base = a.version.token();
        let b = add_span(c, m, &d, &base, "Beta words there.", None, reviewer)?;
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

/// A pending request of session `s1` for `argv`.
fn ask(db: &Db, words: &[String]) -> i64 {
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
    db.write_txn("t", move |c, m| exec::request(c, m, &r, &a, T0))
        .unwrap()
        .row
        .id
}

fn approve_cmd(span: &str, base: &str) -> Vec<String> {
    argv(&["jkb", "design", "approve", span, "--base", base])
}

/// `span` approved by `who` (as actor `who`'s label) at the version read now, at `T0 + 10`.
fn approve_now(db: &Db, design: &str, span: &str, who: Approver) {
    let (span, base) = (span.to_owned(), token(db, design));
    let actor = who.label().to_owned();
    db.write_txn(&actor, move |c, m| {
        approve(c, m, &span, &base, &who, T0 + 10)
    })
    .unwrap();
}

fn row(db: &Db, id: i64) -> exec::ExecRow {
    db.read(move |c| exec::get(c, id)).unwrap().unwrap()
}

#[test]
fn an_operator_approval_declines_the_pending_request_for_its_span() {
    let db = Db::open_in_memory().unwrap();
    notify_topic(&db);
    let (d, a, _) = two_spans(&db, Reviewer::Operator);
    let read_at = token(&db, &d);
    let id = ask(&db, &approve_cmd(&a, &read_at));
    assert!(!withdrawn(&db, id));

    approve_now(&db, &d, &a, Approver::Operator);

    let r = row(&db, id);
    assert_eq!(r.state, ExecState::Declined);
    assert_eq!(r.note.as_deref(), Some(exec::APPROVED_IN_DESIGN));
    assert_eq!(r.ended_at, Some(T0 + 10));
    assert!(withdrawn(&db, id), "the notification stayed up");
    // Attributed to the operator who approved, in the approval's own transaction.
    let (actor, same_txn): (String, bool) = db
        .read(move |c| {
            Ok(c.query_row(
                "SELECT e.actor, e.txn_id = (SELECT MAX(txn_id) FROM changelog \
                     WHERE entity_type = 'items') \
                 FROM changelog e WHERE e.entity_type = 'exec_requests' AND e.entity_id = ?1 \
                 ORDER BY e.id DESC LIMIT 1",
                [id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!(actor, Approver::Operator.label());
    assert!(same_txn, "the decline is not in the approval's transaction");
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
fn an_approval_already_holding_still_ends_a_pending_request() {
    let db = Db::open_in_memory().unwrap();
    let (d, a, _) = two_spans(&db, Reviewer::Operator);
    approve_now(&db, &d, &a, Approver::Operator);
    let id = ask(&db, &approve_cmd(&a, &token(&db, &d)));
    assert_eq!(row(&db, id).state, ExecState::Pending);

    // The span is already approved: `approve` answers it as it is — and still ends the request.
    approve_now(&db, &d, &a, Approver::Operator);
    let r = row(&db, id);
    assert_eq!(r.state, ExecState::Declined);
    assert_eq!(r.note.as_deref(), Some(exec::APPROVED_IN_DESIGN));
}

#[test]
fn approving_a_selection_ends_the_request_for_the_span_it_approves() {
    let db = Db::open_in_memory().unwrap();
    let (d, a, _) = two_spans(&db, Reviewer::Operator);
    let id = ask(&db, &approve_cmd(&a, &token(&db, &d)));
    let (dd, base) = (d.clone(), token(&db, &d));
    db.write_txn("operator", move |c, m| {
        let words = threads::Words::Quote {
            find: "Alpha words here.".to_owned(),
            occurrence: None,
        };
        approve_selection(c, m, &dd, &base, &words, &Approver::Operator, T0 + 10)
    })
    .unwrap();
    assert_eq!(row(&db, id).state, ExecState::Declined);
}

#[test]
fn only_an_exact_request_for_the_approved_span_is_ended() {
    let db = Db::open_in_memory().unwrap();
    let (d, a, b) = two_spans(&db, Reviewer::Operator);
    let v = token(&db, &d);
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

    approve_now(&db, &d, &a, Approver::Operator);
    assert_eq!(row(&db, exact).state, ExecState::Declined);
    for id in [other_span, extra_flag, other_command, both_spans, prefixed] {
        assert_eq!(
            row(&db, id).state,
            ExecState::Pending,
            "{:?}",
            row(&db, id).ask.argv
        );
    }

    // A request naming several spans is not a command `jkb design approve` takes, so the grammar
    // never matches it — not even once every span it names is approved.
    approve_now(&db, &d, &b, Approver::Operator);
    assert_eq!(row(&db, other_span).state, ExecState::Declined);
    for id in [extra_flag, other_command, both_spans, prefixed] {
        assert_eq!(
            row(&db, id).state,
            ExecState::Pending,
            "{:?}",
            row(&db, id).ask.argv
        );
    }
}

#[test]
fn a_running_request_is_left_to_finish() {
    let db = Db::open_in_memory().unwrap();
    let (d, a, _) = two_spans(&db, Reviewer::Operator);
    let id = ask(&db, &approve_cmd(&a, &token(&db, &d)));
    db.write_txn("operator", move |c, m| {
        exec::begin(c, m, id, None, "app", T0 + 1)
    })
    .unwrap();
    approve_now(&db, &d, &a, Approver::Operator);
    let r = row(&db, id);
    assert_eq!(r.state, ExecState::Running);
    assert_eq!(r.note, None);
}

#[test]
fn a_claude_approval_declines_nothing() {
    let db = Db::open_in_memory().unwrap();
    let (d, a, _) = two_spans(&db, Reviewer::Claude);
    let id = ask(&db, &approve_cmd(&a, &token(&db, &d)));
    approve_now(&db, &d, &a, Approver::Claude("session:x".to_owned()));
    assert_eq!(row(&db, id).state, ExecState::Pending);
}

#[test]
fn a_refused_approval_declines_nothing() {
    let db = Db::open_in_memory().unwrap();
    let (d, a, _) = two_spans(&db, Reviewer::Operator);
    let id = ask(&db, &approve_cmd(&a, &token(&db, &d)));
    let span = a.clone();
    let e = db.write_txn("operator", move |c, m| {
        approve(
            c,
            m,
            &span,
            "1.not-a-version-of-it",
            &Approver::Operator,
            T0 + 10,
        )
    });
    assert!(e.is_err());
    assert_eq!(row(&db, id).state, ExecState::Pending);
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
