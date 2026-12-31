//! A chain's rules: filing is atomic and folds, the chain cannot grow, steps begin only in order on
//! an approved chain, a failure stops it and marks the rest not run, the gap and expiry rules, and
//! one delivery at its end.

use proptest::prelude::*;

use super::{
    approve, decline, get, request, stop, withdraw, BasePin, ChainAsk, ChainRequested, ChainRow,
    ChainState, StepAsk, StopReason, CHAIN_STEP_GAP_MS,
};
use crate::exec::{
    begin, finish, refuse, Begun, ExecState, ExecTarget, ExpireReason, Finished, Outcome, PinMode,
    RefuseReason, Requester, TreePin, EXPIRES_AFTER_MS, RUN_GRACE_MS,
};
use crate::exec_delivery::{self, Handed, Ref};
use crate::{Db, Error};

const T0: i64 = 1_800_000_000_000;
const SESSION: &str = "s1";
const RUNNER: &str = "app:1";

fn pin(n: u8) -> TreePin {
    TreePin {
        head: format!("{n:02x}").repeat(20),
        changes: format!("{n:02x}").repeat(32),
    }
}

fn who(session: &str) -> Requester {
    Requester {
        session: session.to_owned(),
        agent_type: None,
        agent_id: None,
        role: "coordinator".to_owned(),
        task: None,
    }
}

fn step(argv: &[&str], mode: PinMode, pin_: Option<TreePin>) -> StepAsk {
    StepAsk {
        target: ExecTarget::Host,
        dir: "/w/repo".to_owned(),
        dir_side: ExecTarget::Host,
        argv: argv.iter().map(|s| (*s).to_owned()).collect(),
        pin: pin_,
        timeout_ms: Some(60_000),
        pin_mode: mode,
    }
}

/// The concrete case: pull on the host (`filed`), then install and pin in the container (`base`).
fn concrete() -> ChainAsk {
    let mut install = step(
        &["cargo", "install", "--offline", "--path", "crates/jkb-cli"],
        PinMode::Base,
        None,
    );
    install.target = ExecTarget::Container;
    install.dir_side = ExecTarget::Container;
    install.dir = "/home/vscode/repos/jkb".to_owned();
    install.timeout_ms = Some(30 * 60_000);
    let mut pin_hook = step(
        &["sudo", "-n", "/usr/local/bin/pin-jkb-hook.sh"],
        PinMode::Base,
        None,
    );
    pin_hook.target = ExecTarget::Container;
    pin_hook.dir_side = ExecTarget::Container;
    pin_hook.dir = "/home/vscode/repos/jkb".to_owned();
    let mut pull = step(
        &["/usr/bin/git", "pull", "--ff-only", "origin", "main"],
        PinMode::Filed,
        Some(pin(1)),
    );
    pull.dir = "/home/vscode/repos/jkb".to_owned();
    ChainAsk {
        reason: "update jkb and re-pin the hook".to_owned(),
        steps: vec![pull, install, pin_hook],
    }
}

/// Three `filed` steps, each pinned.
fn three() -> ChainAsk {
    ChainAsk {
        reason: "build, test, install".to_owned(),
        steps: vec![
            step(&["make", "a"], PinMode::Filed, Some(pin(1))),
            step(&["make", "b"], PinMode::Filed, Some(pin(1))),
            step(&["make", "c"], PinMode::Filed, Some(pin(1))),
        ],
    }
}

fn try_file(db: &Db, a: &ChainAsk, now: i64) -> crate::Result<ChainRequested> {
    let a = a.clone();
    db.write_txn("t", move |c, m| request(c, m, &who(SESSION), &a, now))
}

fn file(db: &Db, a: &ChainAsk, now: i64) -> ChainRow {
    try_file(db, a, now).unwrap().chain
}

fn chain(db: &Db, id: i64) -> ChainRow {
    db.read(move |c| get(c, id)).unwrap().unwrap()
}

fn try_approve(
    db: &Db,
    id: i64,
    base: Option<&str>,
    pins: Vec<BasePin>,
    now: i64,
) -> crate::Result<ChainRow> {
    let base = base.map(str::to_owned);
    db.write_txn("t", move |c, m| {
        approve(c, m, id, "operator", base.as_deref(), &pins, now)
    })
}

fn try_begin(db: &Db, step: i64, p: Option<TreePin>, now: i64) -> crate::Result<Begun> {
    db.write_txn("t", move |c, m| {
        begin(c, m, step, p.as_ref(), None, RUNNER, now)
    })
}

fn end(db: &Db, step: i64, outcome: Outcome, code: Option<i64>, now: i64) {
    db.write_txn("t", move |c, m| {
        finish(
            c,
            m,
            step,
            &Finished {
                runner: RUNNER,
                outcome,
                exit_status: code,
                tail: b"",
                total_bytes: 0,
                log_path: None,
            },
            now,
        )
    })
    .unwrap();
}

/// Run step `i` of `c` (0-based) to an exit with `code`.
fn run(db: &Db, c: &ChainRow, i: usize, p: Option<TreePin>, code: i64, now: i64) {
    let id = c.steps[i].id;
    assert!(matches!(
        try_begin(db, id, p, now).unwrap(),
        Begun::Running(_)
    ));
    end(db, id, Outcome::Exited, Some(code), now + 1);
}

fn states(c: &ChainRow) -> Vec<ExecState> {
    c.steps.iter().map(|s| s.state).collect()
}

fn is_stale(e: &Error) -> bool {
    matches!(e, Error::Stale(_))
}

fn is_invalid(e: &Error) -> bool {
    matches!(e, Error::Types(jkb_types::Error::Validation(_)))
}

/// What the hook takes for the session at `now`, acknowledged at once.
fn take(db: &Db, now: i64) -> Vec<Handed> {
    let handed = db
        .write_txn("t", move |c, m| {
            exec_delivery::take_for_hook(c, m, SESSION, None, now)
        })
        .unwrap();
    let ids: Vec<Ref> = handed.iter().map(Handed::id).collect();
    db.write_txn("t", move |c, _| {
        exec_delivery::ack_hook(c, SESSION, &ids, now)
    })
    .unwrap();
    handed
}

fn count(db: &Db, sql: &'static str) -> i64 {
    db.read(move |c| Ok(c.query_row(sql, [], |r| r.get(0))?))
        .unwrap()
}

#[test]
fn filing_writes_the_chain_its_steps_and_one_delivery_row_atomically() {
    let db = Db::open_in_memory().unwrap();
    let c = file(&db, &three(), T0);
    assert_eq!(c.state, ChainState::Pending);
    assert_eq!(c.step_count, 3);
    assert_eq!(c.wire_id(), format!("exec-chain-{}", c.id));
    assert_eq!(states(&c), vec![ExecState::Pending; 3]);
    for (i, s) in c.steps.iter().enumerate() {
        let link = s.chain.unwrap();
        assert_eq!((link.id, link.pos), (c.id, i64::try_from(i + 1).unwrap()));
        assert_eq!(s.expires_at, c.expires_at);
    }
    assert_eq!(c.expires_at, T0 + EXPIRES_AFTER_MS);
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM exec_delivery WHERE kind = 'exec_chain_result'"
        ),
        1
    );
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM exec_delivery WHERE kind = 'exec_result'"
        ),
        0,
        "a chain's steps have no delivery rows of their own"
    );

    // An invalid step anywhere writes nothing at all.
    let mut bad = three();
    bad.steps[2].argv = vec![];
    let e = try_file(&db, &bad, T0).unwrap_err();
    assert!(is_invalid(&e), "{e}");
    assert_eq!(count(&db, "SELECT count(*) FROM exec_chains"), 1);
    assert_eq!(count(&db, "SELECT count(*) FROM exec_requests"), 3);
}

#[test]
fn an_identical_re_file_folds_and_a_standalone_request_never_folds_into_a_step() {
    let db = Db::open_in_memory().unwrap();
    let c = file(&db, &three(), T0);
    let again = try_file(&db, &three(), T0 + 5).unwrap();
    assert!(again.folded);
    assert_eq!(again.chain.id, c.id);
    assert_eq!(count(&db, "SELECT count(*) FROM exec_requests"), 3);

    // Another reason folds too; another step order does not.
    let mut reworded = three();
    reworded.reason = "the same, in other words".to_owned();
    assert!(try_file(&db, &reworded, T0 + 6).unwrap().folded);
    let mut swapped = three();
    swapped.steps.swap(0, 1);
    assert!(!try_file(&db, &swapped, T0 + 7).unwrap().folded);

    // A standalone request identical to step 1 is its own row, and supersedes nothing in the chain.
    let a = crate::exec::Ask {
        target: ExecTarget::Host,
        dir: "/w/repo".to_owned(),
        dir_side: ExecTarget::Host,
        argv: vec!["make".to_owned(), "a".to_owned()],
        reason: String::new(),
        pin: Some(pin(1)),
        timeout_ms: Some(60_000),
    };
    let r = db
        .write_txn("t", move |cn, m| {
            crate::exec::request(cn, m, &who(SESSION), &a, T0 + 8)
        })
        .unwrap();
    assert!(!r.folded);
    assert!(r.row.chain.is_none());
    assert_eq!(chain(&db, c.id).steps[0].state, ExecState::Pending);
}

#[test]
fn a_chain_is_refused_for_its_shape_its_budget_and_a_design_approval() {
    let db = Db::open_in_memory().unwrap();
    let one = ChainAsk {
        reason: String::new(),
        steps: vec![step(&["make"], PinMode::Filed, None)],
    };
    assert!(is_invalid(&try_file(&db, &one, T0).unwrap_err()));
    let nine = ChainAsk {
        reason: String::new(),
        steps: (0..9)
            .map(|i| step(&["make", &i.to_string()], PinMode::Filed, None))
            .collect(),
    };
    assert!(is_invalid(&try_file(&db, &nine, T0).unwrap_err()));

    let mut base_first = three();
    base_first.steps[0].pin_mode = PinMode::Base;
    base_first.steps[0].pin = None;
    let e = try_file(&db, &base_first, T0).unwrap_err();
    assert!(e.to_string().contains("step 1"), "{e}");

    let mut base_pinned = three();
    base_pinned.steps[1].pin_mode = PinMode::Base;
    assert!(is_invalid(&try_file(&db, &base_pinned, T0).unwrap_err()));

    // Two hours of timeouts leave no room for the gaps between steps.
    let mut long = three();
    for s in &mut long.steps {
        s.timeout_ms = Some(40 * 60_000);
    }
    let e = try_file(&db, &long, T0).unwrap_err();
    assert!(e.to_string().contains("two hours"), "{e}");
    // The concrete case fits.
    try_file(&db, &concrete(), T0).unwrap();

    for argv in [
        vec!["jkb", "design", "approve", "span:x-1", "--base", "v1"],
        vec!["/home/u/.cargo/bin/jkb", "design", "approve-selection", "x"],
    ] {
        let mut a = three();
        a.steps[1].argv = argv.iter().map(|s| (*s).to_owned()).collect();
        let e = try_file(&db, &a, T0).unwrap_err();
        assert!(e.to_string().contains("design approve"), "{e}");
    }
}

#[test]
fn a_step_never_begins_before_approval_out_of_order_or_after_a_failed_predecessor() {
    let db = Db::open_in_memory().unwrap();
    let c = file(&db, &three(), T0);
    let e = try_begin(&db, c.steps[0].id, Some(pin(1)), T0 + 1).unwrap_err();
    assert!(
        is_stale(&e) && e.to_string().contains("not approved"),
        "{e}"
    );
    try_approve(&db, c.id, None, vec![], T0 + 2).unwrap();

    // Step 2 before step 1, and step 3 before both: refused, consuming nothing.
    for i in [1, 2] {
        let e = try_begin(&db, c.steps[i].id, Some(pin(1)), T0 + 3).unwrap_err();
        assert!(
            is_stale(&e) && e.to_string().contains("out of order"),
            "{e}"
        );
    }
    assert_eq!(states(&chain(&db, c.id)), vec![ExecState::Pending; 3]);

    // While step 1 runs, step 2 is still not its turn.
    assert!(matches!(
        try_begin(&db, c.steps[0].id, Some(pin(1)), T0 + 4).unwrap(),
        Begun::Running(_)
    ));
    let e = try_begin(&db, c.steps[1].id, Some(pin(1)), T0 + 5).unwrap_err();
    assert!(is_stale(&e), "{e}");

    // Step 1 fails: the chain stops, and step 2 can never begin.
    end(&db, c.steps[0].id, Outcome::Exited, Some(3), T0 + 6);
    let after = chain(&db, c.id);
    assert_eq!(after.state, ChainState::Stopped);
    assert_eq!(after.stop_reason, Some(StopReason::StepFailed));
    assert_eq!(after.stopped_at_pos, Some(1));
    assert_eq!(
        states(&after),
        vec![ExecState::Finished, ExecState::NotRun, ExecState::NotRun]
    );
    assert!(matches!(
        try_begin(&db, c.steps[1].id, Some(pin(1)), T0 + 7).unwrap(),
        Begun::NotRun(_)
    ));
}

/// A begin or refuse on a step of a chain still pending comes only from a client older than chains,
/// so its refusal says to update the app; a declined chain's step is refused with no such hint,
/// since a chain-aware client reaches that through a race.
#[test]
fn a_pending_chain_s_step_is_refused_with_the_update_hint_and_only_then() {
    let db = Db::open_in_memory().unwrap();
    let c = file(&db, &three(), T0);
    let e = try_begin(&db, c.steps[0].id, Some(pin(1)), T0 + 1).unwrap_err();
    let text = e.to_string();
    assert!(is_stale(&e), "{e}");
    assert!(text.contains("not approved"), "{e}");
    assert!(text.contains("Update from main"), "{e}");
    assert!(text.contains(&c.wire_id()), "{e}");

    let first = c.steps[0].id;
    let e = db
        .write_txn("t", move |cn, m| {
            refuse(cn, m, first, RefuseReason::AuditRefused, T0 + 2)
        })
        .unwrap_err();
    assert!(is_stale(&e), "{e}");
    assert!(e.to_string().contains("not approved"), "{e}");
    assert!(e.to_string().contains("Update from main"), "{e}");
    assert_eq!(states(&chain(&db, c.id)), vec![ExecState::Pending; 3]);

    let id = c.id;
    db.write_txn("t", move |cn, m| decline(cn, m, id, "no", T0 + 3))
        .unwrap();
    let e = try_begin(&db, c.steps[0].id, Some(pin(1)), T0 + 4).unwrap_err();
    assert!(is_stale(&e), "{e}");
    assert!(e.to_string().contains("declined"), "{e}");
    assert!(!e.to_string().contains("Update from main"), "{e}");
}

#[test]
fn every_step_exiting_0_finishes_the_chain_and_it_is_delivered_once() {
    let db = Db::open_in_memory().unwrap();
    let c = file(&db, &three(), T0);
    try_approve(&db, c.id, None, vec![], T0 + 1).unwrap();
    run(&db, &c, 0, Some(pin(1)), 0, T0 + 2);
    assert!(
        take(&db, T0 + 4).is_empty(),
        "nothing is due before the chain ends"
    );
    run(&db, &c, 1, Some(pin(1)), 0, T0 + 5);
    run(&db, &c, 2, Some(pin(1)), 0, T0 + 8);
    let done = chain(&db, c.id);
    assert_eq!(done.state, ChainState::Finished);
    assert_eq!(done.ended_at, Some(T0 + 9));
    let handed = take(&db, T0 + 10);
    assert_eq!(handed.len(), 1);
    assert_eq!(handed[0].id(), Ref::Chain(c.id));
    let text = handed[0].text();
    assert!(text.contains(&c.wire_id()), "{text}");
    assert!(text.contains("every step exited 0"), "{text}");
    for s in &done.steps {
        assert!(text.contains(&s.wire_id()), "{text}");
    }
    assert!(take(&db, T0 + 11).is_empty(), "delivered exactly once");
}

/// Exit ≠ 0, a refusal and an interrupt each stop the chain, mark the rest not run, and deliver once,
/// naming the step that stopped it.
#[test]
fn a_failure_a_refusal_and_an_interrupt_each_stop_the_chain() {
    for how in ["exit", "refuse", "tree", "interrupt", "settled"] {
        let db = Db::open_in_memory().unwrap();
        let c = file(&db, &three(), T0);
        try_approve(&db, c.id, None, vec![], T0 + 1).unwrap();
        run(&db, &c, 0, Some(pin(1)), 0, T0 + 2);
        let second = c.steps[1].id;
        let mut now = T0 + 10;
        let expected = match how {
            "exit" => {
                run(&db, &c, 1, Some(pin(1)), 101, T0 + 5);
                StopReason::StepFailed
            }
            "refuse" => {
                db.write_txn("t", move |cn, m| {
                    refuse(cn, m, second, RefuseReason::AuditRefused, T0 + 5)
                })
                .unwrap();
                StopReason::StepRefused
            }
            "tree" => {
                assert!(matches!(
                    try_begin(&db, second, Some(pin(2)), T0 + 5).unwrap(),
                    Begun::Refused(_)
                ));
                StopReason::StepRefused
            }
            "interrupt" => {
                try_begin(&db, second, Some(pin(1)), T0 + 5).unwrap();
                end(&db, second, Outcome::Interrupted, None, T0 + 6);
                StopReason::StepInterrupted
            }
            _ => {
                // Its runner went quiet: settle interrupts it, and the chain stops with it — but its
                // result is held while the runner may still report its own.
                try_begin(&db, second, Some(pin(1)), T0 + 5).unwrap();
                now = T0 + 5 + 60_000 + RUN_GRACE_MS + 1;
                assert!(take(&db, now).is_empty(), "held while provisional");
                now = T0 + crate::exec::LATEST_END_MS + 1;
                StopReason::StepInterrupted
            }
        };
        let after = chain(&db, c.id);
        assert_eq!(after.state, ChainState::Stopped, "{how}");
        assert_eq!(after.stop_reason, Some(expected), "{how}");
        assert_eq!(after.stopped_at_pos, Some(2), "{how}");
        assert_eq!(after.steps[2].state, ExecState::NotRun, "{how}");
        assert_eq!(after.steps[2].started_at, None, "{how}");
        let handed = take(&db, now);
        assert_eq!(handed.len(), 1, "{how}");
        let text = handed[0].text();
        assert!(
            text.contains(&format!("step 2 ({})", c.steps[1].wire_id())),
            "{how}: {text}"
        );
        assert!(take(&db, now + 1).is_empty(), "{how}: delivered once");
    }
}

#[test]
fn the_gap_rule_stops_an_approved_chain_whose_next_step_did_not_begin() {
    let db = Db::open_in_memory().unwrap();
    let c = file(&db, &three(), T0);
    try_approve(&db, c.id, None, vec![], T0 + 1).unwrap();
    run(&db, &c, 0, Some(pin(1)), 0, T0 + 2);
    // Within the gap, step 2 may still begin; past it, the chain stops and it never will.
    let just = T0 + 3 + CHAIN_STEP_GAP_MS - 1;
    db.write_txn("t", move |cn, m| crate::exec::settle(cn, m, just))
        .unwrap();
    assert_eq!(chain(&db, c.id).state, ChainState::Approved);
    let past = T0 + 3 + CHAIN_STEP_GAP_MS;
    assert!(matches!(
        try_begin(&db, c.steps[1].id, Some(pin(1)), past).unwrap(),
        Begun::NotRun(_)
    ));
    let after = chain(&db, c.id);
    assert_eq!(after.state, ChainState::Stopped);
    assert_eq!(after.stop_reason, Some(StopReason::GapExceeded));
    assert_eq!(after.stopped_at_pos, Some(2));
    assert_eq!(
        states(&after),
        vec![ExecState::Finished, ExecState::NotRun, ExecState::NotRun]
    );

    // The first step's gap runs from the approval.
    let c2 = file(&db, &three(), T0 + 10);
    try_approve(&db, c2.id, None, vec![], T0 + 11).unwrap();
    assert!(matches!(
        try_begin(
            &db,
            c2.steps[0].id,
            Some(pin(1)),
            T0 + 11 + CHAIN_STEP_GAP_MS
        )
        .unwrap(),
        Begun::NotRun(_)
    ));
    assert_eq!(chain(&db, c2.id).stopped_at_pos, Some(1));
}

/// The hook as `jkb_api::exec::inbox_take` runs it on every tool call: the cheap read first, and the
/// take (which settles) only when the read says something is there.
fn hook(db: &Db, agent_id: Option<&'static str>, now: i64) -> Vec<Handed> {
    let any = db
        .read(move |c| exec_delivery::any_for_hook(c, SESSION, agent_id, now))
        .unwrap();
    if any {
        take(db, now)
    } else {
        Vec::new()
    }
}

/// Step 1 exits 0 and the app quits before step 2: nothing but the hook ever runs again. Its cheap
/// read sees the chain past its gap (the rule settle applies), so the take settles the chain and
/// the session is told it stopped.
#[test]
fn only_the_hook_delivers_a_chain_stopped_by_the_step_gap() {
    let db = Db::open_in_memory().unwrap();
    let c = file(&db, &three(), T0);
    try_approve(&db, c.id, None, vec![], T0 + 1).unwrap();
    run(&db, &c, 0, Some(pin(1)), 0, T0 + 2);
    let ended = T0 + 3;
    assert!(
        hook(&db, None, ended + CHAIN_STEP_GAP_MS - 1).is_empty(),
        "within the gap, step 2 may still begin"
    );
    assert_eq!(chain(&db, c.id).state, ChainState::Approved);

    let past = ended + CHAIN_STEP_GAP_MS;
    // A subagent's read never speaks for the main agent's chain.
    assert!(!db
        .read(move |cn| exec_delivery::any_for_hook(cn, SESSION, Some("sub-1"), past))
        .unwrap());
    let handed = hook(&db, None, past);
    assert_eq!(handed.len(), 1, "the hook's read saw the gap");
    assert_eq!(handed[0].id(), Ref::Chain(c.id));
    let stopped = chain(&db, c.id);
    assert_eq!(stopped.state, ChainState::Stopped);
    assert_eq!(stopped.stop_reason, Some(StopReason::GapExceeded));
    assert_eq!(stopped.stopped_at_pos, Some(2));
    let text = handed[0].text();
    assert!(text.contains(&c.steps[1].wire_id()), "{text}");
    assert!(
        hook(&db, None, past + 1).is_empty(),
        "delivered exactly once"
    );

    // The first step's gap runs from the approval, and the hook sees that one too.
    let c2 = file(&db, &three(), T0 + 10);
    try_approve(&db, c2.id, None, vec![], T0 + 11).unwrap();
    assert!(hook(&db, None, T0 + 11 + CHAIN_STEP_GAP_MS - 1).is_empty());
    let handed = hook(&db, None, T0 + 11 + CHAIN_STEP_GAP_MS);
    assert_eq!(handed.len(), 1);
    assert_eq!(handed[0].id(), Ref::Chain(c2.id));
    assert_eq!(chain(&db, c2.id).stopped_at_pos, Some(1));
}

#[test]
fn an_approved_chain_s_steps_never_expire_and_a_pending_chain_expires_whole() {
    let db = Db::open_in_memory().unwrap();
    let late = file(&db, &three(), T0);
    let pending = file(&db, &concrete(), T0);
    // Approved a moment before its expiry; step 1 runs past it.
    let at = T0 + EXPIRES_AFTER_MS - 10;
    try_approve(&db, late.id, None, vec![], at).unwrap();
    try_begin(&db, late.steps[0].id, Some(pin(1)), at + 1).unwrap();
    end(&db, late.steps[0].id, Outcome::Exited, Some(0), at + 20);
    run(&db, &late, 1, Some(pin(1)), 0, at + 30);
    let l = chain(&db, late.id);
    assert_eq!(l.state, ChainState::Approved);
    assert_eq!(
        l.steps[2].state,
        ExecState::Pending,
        "never expired as unanswered"
    );
    run(&db, &late, 2, Some(pin(1)), 0, at + 40);
    assert_eq!(chain(&db, late.id).state, ChainState::Finished);

    let p = chain(&db, pending.id);
    assert_eq!(p.state, ChainState::Expired);
    assert_eq!(p.expire_reason, Some(ExpireReason::Unanswered));
    assert!(p.steps.iter().all(
        |s| s.state == ExecState::Expired && s.expire_reason == Some(ExpireReason::Unanswered)
    ));
    let e = try_approve(&db, pending.id, Some(&pin(9).head), vec![], at + 50).unwrap_err();
    assert!(is_stale(&e), "{e}");
}

#[test]
fn a_step_is_declined_and_withdrawn_only_with_its_chain() {
    let db = Db::open_in_memory().unwrap();
    let filed = file(&db, &three(), T0);
    let step2 = filed.steps[1].id;
    let e = db
        .write_txn("t", move |cn, m| {
            crate::exec::decline(cn, m, step2, "no", T0 + 1)
        })
        .unwrap_err();
    assert!(e.to_string().contains(&filed.wire_id()), "{e}");
    let e = db
        .write_txn("t", move |cn, m| {
            crate::exec::withdraw(cn, m, step2, SESSION, T0 + 1)
        })
        .unwrap_err();
    assert!(e.to_string().contains(&filed.wire_id()), "{e}");

    let id = filed.id;
    let e = db
        .write_txn("t", move |cn, m| withdraw(cn, m, id, "another", T0 + 2))
        .unwrap_err();
    assert!(
        matches!(e, Error::Types(jkb_types::Error::NotFound(_))),
        "{e}"
    );
    let withdrawn = db
        .write_txn("t", move |cn, m| withdraw(cn, m, id, SESSION, T0 + 2))
        .unwrap();
    assert_eq!(withdrawn.state, ChainState::Expired);
    assert_eq!(withdrawn.expire_reason, Some(ExpireReason::Withdrawn));
    assert!(withdrawn
        .steps
        .iter()
        .all(|s| s.state == ExecState::Expired));
    assert_eq!(
        take(&db, T0 + 3).len(),
        1,
        "the session hears the withdrawal once"
    );

    let c2 = file(&db, &three(), T0 + 4).id;
    let declined = db
        .write_txn("t", move |cn, m| decline(cn, m, c2, "ask for one", T0 + 5))
        .unwrap();
    assert_eq!(declined.state, ChainState::Declined);
    assert!(declined
        .steps
        .iter()
        .all(|s| s.state == ExecState::Declined));
    let e = try_approve(&db, c2, None, vec![], T0 + 6).unwrap_err();
    assert!(is_stale(&e), "{e}");
}

#[test]
fn the_operator_stops_an_approved_chain_and_the_running_step_finishes() {
    let db = Db::open_in_memory().unwrap();
    let c = file(&db, &three(), T0);
    let id = c.id;
    let e = db
        .write_txn("t", move |cn, m| stop(cn, m, id, T0 + 1))
        .unwrap_err();
    assert!(
        is_stale(&e),
        "a pending chain is declined, not stopped: {e}"
    );
    try_approve(&db, id, None, vec![], T0 + 1).unwrap();
    try_begin(&db, c.steps[0].id, Some(pin(1)), T0 + 2).unwrap();
    let s = db
        .write_txn("t", move |cn, m| stop(cn, m, id, T0 + 3))
        .unwrap();
    assert_eq!(s.state, ChainState::Stopped);
    assert_eq!(s.stop_reason, Some(StopReason::OperatorStopped));
    assert_eq!(s.stopped_at_pos, Some(2));
    assert_eq!(
        states(&s),
        vec![ExecState::Running, ExecState::NotRun, ExecState::NotRun]
    );
    assert!(take(&db, T0 + 4).is_empty(), "not due while a step runs");
    end(&db, c.steps[0].id, Outcome::Exited, Some(0), T0 + 5);
    assert_eq!(chain(&db, id).state, ChainState::Stopped, "stays stopped");
    assert_eq!(take(&db, T0 + 6).len(), 1);
}

/// The concrete scenario: step 1 is pinned P0 when filed; after it pulls, the tree pins (`B`, `P_B`); a
/// `base` step approved with (`B`, `P_B`) begins on exactly that tree, and refuses P0.
#[test]
fn a_base_step_runs_only_on_the_verified_base_commit() {
    let db = Db::open_in_memory().unwrap();
    let c = file(&db, &concrete(), T0);
    let b = pin(7);
    let p_b = BasePin {
        pos: 2,
        pin: b.clone(),
    };

    // The approval names the base, pins every `base` step, and only with the base's label.
    let e = try_approve(&db, c.id, None, vec![], T0 + 1).unwrap_err();
    assert!(is_invalid(&e), "{e}");
    let e = try_approve(&db, c.id, Some(&b.head), vec![p_b.clone()], T0 + 1).unwrap_err();
    assert!(is_invalid(&e), "step 3 has no pin: {e}");
    let wrong = BasePin {
        pos: 3,
        pin: pin(8),
    };
    let e = try_approve(&db, c.id, Some(&b.head), vec![p_b.clone(), wrong], T0 + 1).unwrap_err();
    assert!(is_invalid(&e), "{e}");
    let e = try_approve(
        &db,
        c.id,
        Some(&b.head),
        vec![
            p_b.clone(),
            BasePin {
                pos: 1,
                pin: b.clone(),
            },
        ],
        T0 + 1,
    )
    .unwrap_err();
    assert!(is_invalid(&e), "step 1 is filed: {e}");
    let both = vec![
        p_b,
        BasePin {
            pos: 3,
            pin: b.clone(),
        },
    ];
    let a = try_approve(&db, c.id, Some(&b.head), both, T0 + 1).unwrap();
    assert_eq!(a.base_sha.as_deref(), Some(b.head.as_str()));
    assert_eq!(a.steps[1].ask.pin.as_ref(), Some(&b));

    run(&db, &c, 0, Some(pin(1)), 0, T0 + 2);
    // The tree as it was when the chain was filed is not the base: refused, and the chain stops.
    assert!(matches!(
        try_begin(&db, c.steps[1].id, Some(pin(1)), T0 + 4).unwrap(),
        Begun::Refused(_)
    ));
    let after = chain(&db, c.id);
    assert_eq!(after.stop_reason, Some(StopReason::StepRefused));
    assert_eq!(after.steps[2].state, ExecState::NotRun);

    // And on the base, it runs.
    let c2 = file(&db, &concrete(), T0 + 10);
    let both = vec![
        BasePin {
            pos: 2,
            pin: b.clone(),
        },
        BasePin {
            pos: 3,
            pin: b.clone(),
        },
    ];
    try_approve(&db, c2.id, Some(&b.head), both, T0 + 11).unwrap();
    run(&db, &c2, 0, Some(pin(1)), 0, T0 + 12);
    run(&db, &c2, 1, Some(b.clone()), 0, T0 + 14);
    run(&db, &c2, 2, Some(b), 0, T0 + 16);
    assert_eq!(chain(&db, c2.id).state, ChainState::Finished);
}

/// The schema refuses an added step and a changed step count, on a pending chain and an approved
/// one alike, whatever writes them.
#[test]
fn the_schema_refuses_growing_or_reshaping_a_filed_chain() {
    let db = Db::open_in_memory().unwrap();
    let pending = file(&db, &three(), T0).id;
    let approved = file(&db, &concrete(), T0).id;
    try_approve(
        &db,
        approved,
        Some(&pin(7).head),
        vec![
            BasePin {
                pos: 2,
                pin: pin(7),
            },
            BasePin {
                pos: 3,
                pin: pin(7),
            },
        ],
        T0 + 1,
    )
    .unwrap();
    for id in [pending, approved] {
        let grow = db.write_txn("t", move |c, _| {
            Ok(c.execute(
                "INSERT INTO exec_requests (created_at, expires_at, session, role, target, dir, \
                     dir_side, argv, reason, timeout_ms, state, chain_id, chain_pos, pin_mode) \
                 VALUES (1, 2, 's1', 'r', 'host', '/w', 'host', '[\"x\"]', '', 1000, 'pending', \
                         ?1, 4, 'filed')",
                [id],
            )?)
        });
        assert!(grow.is_err(), "a step was added to chain {id}");
        for sql in [
            "UPDATE exec_chains SET step_count = 4 WHERE id = ?1",
            "UPDATE exec_chains SET digest = printf('%064d', 0) WHERE id = ?1",
            "UPDATE exec_chains SET sealed = 0 WHERE id = ?1",
            "UPDATE exec_requests SET argv = '[\"rm\"]' WHERE chain_id = ?1 AND chain_pos = 2",
            "UPDATE exec_requests SET chain_pos = 5 WHERE chain_id = ?1 AND chain_pos = 3",
        ] {
            let r = db.write_txn("t", move |c, _| Ok(c.execute(sql, [id])?));
            assert!(r.is_err(), "{sql} changed chain {id}");
        }
        // A standalone request cannot be moved into the chain either.
        let moved_in = db.write_txn("t", move |c, _| {
            c.execute(
                "INSERT INTO exec_requests (created_at, expires_at, session, role, target, dir, \
                     dir_side, argv, reason, timeout_ms, state) \
                 VALUES (1, 2, 's9', 'r', 'host', '/w', 'host', '[\"y\"]', '', 1000, 'pending')",
                [],
            )?;
            Ok(c.execute(
                "UPDATE exec_requests SET chain_id = ?1, chain_pos = 4, pin_mode = 'filed' \
                 WHERE session = 's9'",
                [id],
            )?)
        });
        assert!(moved_in.is_err(), "a request was moved into chain {id}");
    }
    // An approved chain's base pin is recorded once.
    let r = db.write_txn("t", move |c, _| {
        Ok(c.execute(
            "UPDATE exec_requests SET pin_changes = printf('%064d', 1) \
             WHERE chain_id = ?1 AND chain_pos = 2",
            [approved],
        )?)
    });
    assert!(r.is_err(), "a recorded pin changed");
}

#[test]
fn undo_refuses_a_chain_s_entries() {
    let db = Db::open_in_memory().unwrap();
    let id = file(&db, &three(), T0).id;
    db.write_txn("t", move |c, m| decline(c, m, id, "no", T0 + 1))
        .unwrap();
    let txn: i64 = db
        .read(|c| {
            Ok(c.query_row(
                "SELECT MAX(txn_id) FROM changelog WHERE entity_type = 'exec_chains'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let e = db
        .write_txn("t", move |c, m| crate::undo::undo(c, m, txn))
        .unwrap_err();
    assert!(e.to_string().contains("exec_"), "{e}");
    assert_eq!(chain(&db, id).state, ChainState::Declined);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Over arbitrary outcomes: at most one step runs at a time, steps begin in position order, the
    /// chain ends exactly once, and its result is due exactly once.
    #[test]
    fn a_chain_runs_in_order_and_ends_once(
        n in 2usize..=5,
        codes in proptest::collection::vec(prop_oneof![4 => Just(0i64), 1 => 1i64..3], 5),
        skip in proptest::collection::vec(any::<bool>(), 5),
    ) {
        let db = Db::open_in_memory().unwrap();
        let ask = ChainAsk {
            reason: String::new(),
            steps: (0..n)
                .map(|i| step(&["make", &i.to_string()], PinMode::Filed, Some(pin(1))))
                .collect(),
        };
        let c = file(&db, &ask, T0);
        try_approve(&db, c.id, None, vec![], T0).unwrap();
        let mut now = T0 + 1;
        let mut begun = Vec::new();
        for _round in 0..(2 * n) {
            // Try every step; only the one whose turn it is may begin.
            for (i, s) in c.steps.iter().enumerate() {
                if skip[i % 5] && i > 0 && begun.len() == i {
                    // Leave a gap past the rule instead of beginning it.
                    now += CHAIN_STEP_GAP_MS;
                    db.write_txn("t", move |cn, m| crate::exec::settle(cn, m, now)).unwrap();
                }
                if let Ok(Begun::Running(_)) = try_begin(&db, s.id, Some(pin(1)), now) {
                    let running = chain(&db, c.id)
                        .steps
                        .iter()
                        .filter(|x| x.state == ExecState::Running)
                        .count();
                    prop_assert_eq!(running, 1);
                    begun.push(i);
                    end(&db, s.id, Outcome::Exited, Some(codes[i % 5]), now + 1);
                }
                now += 2;
            }
        }
        let sorted: Vec<usize> = (0..begun.len()).collect();
        prop_assert_eq!(&begun, &sorted, "steps begin in position order");
        let done = chain(&db, c.id);
        prop_assert!(done.state.is_terminal());
        let ok = begun.len() == n && begun.iter().all(|i| codes[i % 5] == 0);
        prop_assert_eq!(done.state == ChainState::Finished, ok);
        let ends = count(
            &db,
            "SELECT count(*) FROM changelog WHERE entity_type = 'exec_chains' \
               AND json_extract(after, '$.state') IN ('finished', 'stopped')",
        );
        prop_assert_eq!(ends, 1, "the chain ends exactly once");
        prop_assert_eq!(take(&db, now + 10).len(), 1);
        prop_assert!(take(&db, now + 11).is_empty());
    }
}

/// A chain step is never re-pinned (the Executions design, "the tree pin": chains are unchanged), even
/// when the step before it is what changed its tree — exec-chain-15's step 7, a read-only `git status`
/// refused after step 6's `git checkout`: the runner's re-pin is an error that consumes nothing, the
/// step is refused `tree_changed` as ever, and the schema refuses a re-pin written to a step by hand.
#[test]
fn a_chain_step_whose_tree_an_earlier_step_changed_is_never_re_pinned() {
    let db = Db::open_in_memory().unwrap();
    let c = file(&db, &three(), T0);
    try_approve(&db, c.id, None, vec![], T0 + 1).unwrap();
    assert!(matches!(
        try_begin(&db, c.steps[0].id, Some(pin(1)), T0 + 2).unwrap(),
        Begun::Running(_)
    ));
    end(&db, c.steps[0].id, Outcome::Exited, Some(0), T0 + 3);

    // Step 1 moved the checkout: step 2's tree is now a clean checkout of another commit.
    let base = "c8aece5c00000000000000000000000000000000";
    let onto = TreePin {
        head: base.to_owned(),
        changes: "09".repeat(32),
    };
    let step2 = c.steps[1].id;
    let (o, at) = (onto.clone(), T0 + 4);
    let e = db
        .write_txn("t", move |c, m| {
            begin(c, m, step2, Some(&o), Some(base), RUNNER, at)
        })
        .unwrap_err();
    assert!(
        is_invalid(&e) && e.to_string().contains("chain step"),
        "{e}"
    );
    // The schema refuses a step a re-pin record outright.
    let raw = db
        .write_txn("t", move |c, _| {
            Ok(c.execute(
                "INSERT INTO exec_output (request_id, filed_pin_head, filed_pin_changes, \
                   repin_base) SELECT id, pin_head, pin_changes, ?2 FROM exec_requests \
                   WHERE id = ?1",
                rusqlite::params![step2, base],
            )?)
        })
        .unwrap_err();
    assert!(raw.to_string().contains("never a chain step"), "{raw}");
    assert_eq!(chain(&db, c.id).steps[1].state, ExecState::Pending);

    // Begun on the tree as it is, it is refused, and the chain stops there.
    let Begun::Refused(r) = try_begin(&db, step2, Some(onto), T0 + 5).unwrap() else {
        panic!("a step whose tree changed ran")
    };
    assert_eq!(r.refuse_reason, Some(RefuseReason::TreeChanged));
    assert_eq!(r.repin_base, None);
    let after = chain(&db, c.id);
    assert_eq!(after.state, ChainState::Stopped);
    assert_eq!(after.stop_reason, Some(StopReason::StepRefused));
}
