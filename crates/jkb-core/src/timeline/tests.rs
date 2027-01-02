use rusqlite::{params, Connection};

use super::{
    fold_processes, page, plan_points, session, sessions, task, Event, Source, PAGE_CAP,
    PROCESSES_EVENT, STALLED_AFTER_MS,
};
use crate::task::{create, NewTask};
use crate::Db;
use jkb_types::ItemId;

/// A fixed epoch for the fixtures (Unix ms), so every time below is `T0 + minutes`.
const T0: i64 = 1_800_000_000_000;
const MIN: i64 = 60 * 1000;

const S1: &str = "11111111-aaaa-4bbb-8ccc-000000000001";
const S2: &str = "22222222-aaaa-4bbb-8ccc-000000000002";

/// The ISO-8601 spelling jkb writes, for a Unix-ms time — computed by `SQLite`, as jkb writes it.
const ISO: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', ?1 / 1000.0, 'unixepoch')";

fn db() -> Db {
    Db::open_in_memory().unwrap()
}

fn new_task(db: &Db, uid: &str) -> ItemId {
    let uid = uid.to_owned();
    db.write_txn("test", move |c, m| {
        create(
            c,
            m,
            &NewTask::new(uid, "a task", crate::task::Under::inbox_of("t")),
        )
    })
    .unwrap()
}

/// Run raw fixture SQL in a write transaction.
fn with(db: &Db, f: impl FnOnce(&Connection) + Send + 'static) {
    db.write_txn("test", move |c, _| {
        f(c);
        Ok(())
    })
    .unwrap();
}

fn claim_as(c: &Connection, id: ItemId, owner: &str, at: i64) {
    c.execute(
        &format!("UPDATE items SET claimant_id = ?2, claimed_at = {ISO} WHERE id = ?3"),
        params![at, owner, id.get()],
    )
    .unwrap();
}

fn status_move(
    c: &Connection,
    id: ItemId,
    at: i64,
    from: Option<&str>,
    to: &str,
    agent: Option<&str>,
) {
    c.execute(
        &format!(
            "INSERT INTO task_transitions (txn_id, item_id, at, event, from_status, to_status, agent_id)
             VALUES ('t', ?2, {ISO}, 'move', ?3, ?4, ?5)"
        ),
        params![at, id.get(), from, to, agent],
    )
    .unwrap();
}

fn phase_move(c: &Connection, id: ItemId, at: i64, from: Option<&str>, to: &str, actor: &str) {
    c.execute(
        &format!(
            "INSERT INTO workflow_transitions (txn_id, item_id, at, event, from_phase, to_phase, role, actor)
             VALUES ('t', ?2, {ISO}, 'fire', ?3, ?4, 'implementer', ?5)"
        ),
        params![at, id.get(), from, to, actor],
    )
    .unwrap();
}

fn bind(c: &Connection, session: &str, agent: &str, id: ItemId) {
    c.execute(
        "INSERT INTO agent_bindings (session, agent_id, item_id, bound_at) VALUES (?1, ?2, ?3, 'x')",
        params![session, agent, id.get()],
    )
    .unwrap();
}

fn registry(c: &Connection, session: &str, started: i64, ended: Option<i64>) {
    c.execute(
        "INSERT INTO claude_sessions (session, pid, instance, cwd, started_at, start_source, seen_at,
                                      ended_at, end_reason)
         VALUES (?1, '7', 'h', '/w', ?2, 'startup', ?2, ?3, CASE WHEN ?3 IS NULL THEN NULL ELSE 'other' END)",
        params![session, started, ended],
    )
    .unwrap();
}

fn round(c: &Connection, id: ItemId, ns: &str, actor: &str, at: i64, must_fix: usize) {
    c.execute(
        &format!("INSERT INTO review_rounds (ns, actor, recorded_at) VALUES (?2, ?3, {ISO})"),
        params![at, ns, actor],
    )
    .unwrap();
    let round: i64 = c.last_insert_rowid();
    for n in 0..must_fix {
        c.execute(
            "INSERT INTO review_round_findings (round_id, item_id, must_fix) VALUES (?1, ?2, 1)",
            params![round, 10_000 + i64::try_from(n).unwrap()],
        )
        .unwrap();
    }
    c.execute(
        &format!(
            "INSERT INTO reviews (item_id, kind, ns, sha, actor, at) VALUES (?2, 'recorded', ?3, 'abc', ?4, {ISO})"
        ),
        params![at, id.get(), ns, actor],
    )
    .unwrap();
}

#[test]
fn a_sessions_claim_and_its_bound_subagents_workflow_events_attribute_to_it() {
    let db = db();
    let a = new_task(&db, "task:a");
    let b = new_task(&db, "task:b");
    let c_ = new_task(&db, "task:c");
    with(&db, move |c| {
        claim_as(c, a, &format!("session:12@{S1}:/tmp/wt-a"), T0);
        status_move(
            c,
            a,
            T0,
            Some("open"),
            "in_progress",
            Some(&format!("session:12@{S1}:/tmp/wt-a")),
        );
        bind(c, S1, "agent-x", b);
        phase_move(
            c,
            b,
            T0 + MIN,
            Some("implement"),
            "review",
            "swarm-implementer@agent-x",
        );
        phase_move(
            c,
            a,
            T0 + 2 * MIN,
            Some("design"),
            "implement",
            &format!("session:{S1}"),
        );
        // Not S1's: an unbound subagent, another session's worktree claim.
        phase_move(
            c,
            c_,
            T0 + 3 * MIN,
            Some("implement"),
            "review",
            "swarm-implementer@agent-y",
        );
        status_move(
            c,
            c_,
            T0 + 4 * MIN,
            Some("open"),
            "in_progress",
            Some(&format!("session:3@{S2}:/w")),
        );
        registry(c, S1, T0 - MIN, None);
    });
    let t = db.read(|c| session(c, S1, None, T0 + 5 * MIN)).unwrap();
    let seen: Vec<(Source, Option<&str>)> = t
        .events
        .iter()
        .map(|e| (e.source, e.task.as_deref()))
        .collect();
    assert_eq!(
        seen,
        vec![
            (Source::Session, None),
            (Source::Claim, Some("task:a")),
            (Source::Status, Some("task:a")),
            (Source::Workflow, Some("task:b")),
            (Source::Workflow, Some("task:a")),
        ]
    );
    let lanes: Vec<(&str, bool, Vec<String>)> = t
        .tasks
        .iter()
        .map(|l| (l.uid.as_str(), l.holds_claim, l.bound_agents.clone()))
        .collect();
    assert_eq!(
        lanes,
        vec![
            ("task:a", true, vec![]),
            ("task:b", false, vec!["agent-x".to_owned()]),
        ]
    );
    assert_eq!(t.summary.claims, 1);
    assert_eq!(t.summary.state, "live");
    assert_eq!(t.summary.last_event_ms, Some(T0 + 2 * MIN));
    assert!(!t.summary.stalled);

    // The other session sees only its own row.
    let other = db.read(|c| session(c, S2, None, T0 + 5 * MIN)).unwrap();
    assert_eq!(other.events.len(), 1);
    assert_eq!(other.events[0].task.as_deref(), Some("task:c"));
    assert_eq!(other.summary.state, "unknown");
}

#[test]
fn stalled_is_a_claim_held_quiet_past_thirty_minutes_by_a_session_that_has_not_ended() {
    let db = db();
    let a = new_task(&db, "task:a");
    with(&db, move |c| {
        registry(c, S1, T0 - MIN, None);
        claim_as(c, a, &format!("session:12@{S1}:/tmp/wt"), T0);
    });
    let at = |now: i64| {
        let o = db.read(move |c| sessions(c, now)).unwrap();
        o.sessions.into_iter().find(|s| s.session == S1).unwrap()
    };
    let calm = at(T0 + 29 * MIN);
    assert!(!calm.stalled);
    assert_eq!(calm.stalled_for_ms, None);
    let quiet = at(T0 + 31 * MIN);
    assert!(quiet.stalled);
    assert_eq!(quiet.stalled_for_ms, Some(31 * MIN));
    const { assert!(31 * MIN > STALLED_AFTER_MS && 29 * MIN < STALLED_AFTER_MS) };

    // An event resets the clock.
    with(&db, move |c| {
        phase_move(
            c,
            a,
            T0 + 20 * MIN,
            Some("design"),
            "implement",
            &format!("session:{S1}"),
        );
    });
    assert!(!at(T0 + 31 * MIN).stalled);

    // An ended session holding the same claim is not stalled: nothing is still at work.
    with(&db, |c| {
        c.execute(
            "UPDATE claude_sessions SET ended_at = ?1, end_reason = 'other'",
            params![T0 + 40 * MIN],
        )
        .unwrap();
    });
    let ended = at(T0 + 120 * MIN);
    assert_eq!(ended.state, "ended");
    assert!(!ended.stalled);
    assert_eq!(ended.ended_at_ms, Some(T0 + 40 * MIN));
}

#[test]
fn a_session_with_no_claim_is_never_stalled() {
    let db = db();
    with(&db, |c| registry(c, S1, T0, None));
    let o = db.read(|c| sessions(c, T0 + 600 * MIN)).unwrap();
    let s = o.sessions.iter().find(|s| s.session == S1).unwrap();
    assert_eq!(s.claims, 0);
    assert!(!s.stalled);
}

#[test]
fn a_process_claim_is_listed_unattributed_never_dropped() {
    let db = db();
    let a = new_task(&db, "task:a");
    let b = new_task(&db, "task:b");
    with(&db, move |c| {
        claim_as(c, a, "build-host:4242", T0);
        // An agent id no session bound is unattributed too.
        claim_as(c, b, "agent:nobody", T0);
    });
    let o = db.read(|c| sessions(c, T0 + MIN)).unwrap();
    assert!(o.sessions.is_empty(), "{:?}", o.sessions);
    let owners: Vec<(&str, &str)> = o
        .unattributed
        .iter()
        .map(|h| (h.uid.as_str(), h.owner.as_str()))
        .collect();
    assert_eq!(
        owners,
        vec![("task:a", "build-host:4242"), ("task:b", "agent:nobody")]
    );
    assert_eq!(o.unattributed[0].claimed_at_ms, Some(T0));
    assert_eq!(o.unattributed[0].title, "a task");
}

/// A claim made through an attested call names its session outright — its main agent's and a
/// subagent's alike — so History, the overview and the session's holds show it with no binding and
/// no process row to match (operator report 2026-12-15: "Tasks: none claimed" for seven claims).
#[test]
fn a_claude_session_claim_attributes_to_its_session_straight_from_the_owner() {
    let db = db();
    let a = new_task(&db, "task:a");
    let b = new_task(&db, "task:b");
    let c_ = new_task(&db, "task:c");
    with(&db, move |c| {
        claim_as(c, a, &format!("claude-session:{S1}"), T0);
        claim_as(c, b, &format!("claude-session:{S1}:sub-1"), T0 + MIN);
        status_move(
            c,
            b,
            T0 + 2 * MIN,
            Some("in_progress"),
            "needs_review",
            Some(&format!("claude-session:{S1}:sub-1")),
        );
        // Another session's, and one whose id merely starts with S1's.
        claim_as(c, c_, &format!("claude-session:{S2}"), T0);
        status_move(
            c,
            c_,
            T0 + 3 * MIN,
            Some("open"),
            "in_progress",
            Some(&format!("claude-session:{S1}x")),
        );
    });
    let o = db.read(|c| sessions(c, T0 + 5 * MIN)).unwrap();
    assert!(o.unattributed.is_empty(), "{:?}", o.unattributed);
    let mut counts: Vec<(&str, usize)> = o
        .sessions
        .iter()
        .map(|s| (s.session.as_str(), s.claims))
        .collect();
    counts.sort_unstable();
    assert_eq!(counts, vec![(S1, 2), (S2, 1)]);

    let t = db.read(|c| session(c, S1, None, T0 + 5 * MIN)).unwrap();
    let seen: Vec<(Source, Option<&str>)> = t
        .events
        .iter()
        .map(|e| (e.source, e.task.as_deref()))
        .collect();
    assert_eq!(
        seen,
        vec![
            (Source::Claim, Some("task:a")),
            (Source::Claim, Some("task:b")),
            (Source::Status, Some("task:b")),
        ]
    );
    assert_eq!(t.summary.claims, 2);
    assert_eq!(t.summary.last_event_ms, Some(T0 + 2 * MIN));
    let holds = db.read(|c| super::holds_of(c, S1)).unwrap();
    assert_eq!(
        holds
            .iter()
            .map(|h| (h.id, h.elsewhere))
            .collect::<Vec<_>>(),
        vec![(a, false), (b, false)]
    );
    for owner in [
        format!("claude-session:{S1}"),
        format!("claude-session:{S1}:sub-1"),
    ] {
        assert_eq!(
            db.read(move |c| super::claimant_sessions(c, &owner))
                .unwrap(),
            vec![S1.to_owned()]
        );
    }
}

#[test]
fn a_bound_agent_claim_attributes_to_its_session() {
    let db = db();
    let a = new_task(&db, "task:a");
    with(&db, move |c| {
        bind(c, S1, "agent-x", a);
        claim_as(c, a, "agent:agent-x", T0);
    });
    let o = db.read(|c| sessions(c, T0 + MIN)).unwrap();
    assert!(o.unattributed.is_empty());
    assert_eq!(o.sessions.len(), 1);
    assert_eq!(o.sessions[0].session, S1);
    assert_eq!(o.sessions[0].claims, 1);
    // No registry row: unknown, and not ended, so it can stall.
    assert_eq!(o.sessions[0].state, "unknown");
}

#[test]
fn a_tasks_four_sources_merge_in_one_stable_order() {
    let db = db();
    let a = new_task(&db, "task:a");
    let owner = format!("session:12@{S1}:/tmp/wt");
    let held = owner.clone();
    with(&db, move |c| {
        // Every source at the same millisecond, written in an order unlike the merged one.
        round(c, a, "reviews/r1", "reviewer@r", T0, 2);
        phase_move(c, a, T0, Some("implement"), "review", "x@y");
        phase_move(c, a, T0, Some("review"), "implement", "x@y");
        status_move(c, a, T0, Some("open"), "in_progress", None);
        claim_as(c, a, &held, T0);
        status_move(c, a, T0 - MIN, None, "open", None);
    });
    let read = || db.read(|c| task(c, "task:a", None)).unwrap();
    let t = read();
    let order: Vec<(Source, Option<String>, Option<String>)> = t
        .events
        .iter()
        .map(|e| (e.source, e.from.clone(), e.to.clone()))
        .collect();
    let s = |v: &str| Some(v.to_owned());
    assert_eq!(
        order,
        vec![
            (Source::Status, None, s("open")),
            (Source::Claim, None, None),
            (Source::Status, s("open"), s("in_progress")),
            (Source::Workflow, s("implement"), s("review")),
            (Source::Workflow, s("review"), s("implement")),
            (Source::Review, None, None),
        ]
    );
    assert_eq!(
        t.events[5].detail.as_deref(),
        Some("reviews/r1: 2 must-fix")
    );
    assert_eq!(t.events[5].actor.as_deref(), Some("reviewer@r"));
    assert_eq!(
        t.claim.as_ref().map(|c| c.owner.as_str()),
        Some(owner.as_str())
    );
    assert_eq!(t.landing.state, "none");
    assert_eq!(read(), t, "the same history reads the same way every time");
}

#[test]
fn visited_counts_only_moves_through_the_real_verbs_and_a_reentered_phase_each_time() {
    use crate::workflow::store::{fire, Actor};
    use crate::workflow::{Phase, WorkflowEvent};
    use jkb_types::TaskStatus;
    let db = db();
    let a = new_task(&db, "task:a");
    db.write_txn("test", move |c, m| {
        let op = Actor::operator();
        // The first fire pins the strategy (a `pin_strategy` row, design -> design) before it moves.
        for (event, reason, stated) in [
            (WorkflowEvent::SubmitDesign, None, None),
            (WorkflowEvent::ApproveDesign, None, None),
            (WorkflowEvent::SubmitWork, None, None),
            (
                WorkflowEvent::Override,
                Some("again"),
                Some(Phase::Implement),
            ),
            (WorkflowEvent::SubmitWork, None, None),
        ] {
            fire(c, m, a, event, &op, reason, stated, None)?;
        }
        crate::task::set_status(c, m, a, TaskStatus::InProgress)?;
        // A note (`jkb task start --onto`) is a row, never a move.
        let facts = crate::task::observe(c, a)?;
        crate::transition::note(c, m, a, &facts, &crate::transition::Labels::default())?;
        Ok(())
    })
    .unwrap();
    let t = db.read(|c| task(c, "task:a", None)).unwrap();
    let phases: Vec<(&str, &str, &str, u32)> = t
        .visited
        .iter()
        .map(|v| (v.from.as_str(), v.event.as_str(), v.to.as_str(), v.count))
        .collect();
    let statuses: Vec<(&str, &str, &str, u32)> = t
        .visited_status
        .iter()
        .map(|v| (v.from.as_str(), v.event.as_str(), v.to.as_str(), v.count))
        .collect();
    assert!(
        t.events.iter().any(|e| e.event == "pin_strategy"),
        "the pin is on the timeline"
    );
    assert!(t.events.iter().any(|e| e.event == "note"), "and the note");
    assert_eq!(
        phases,
        vec![
            ("design", "submit_design", "design_review", 1),
            ("design_review", "approve_design", "implement", 1),
            ("implement", "submit_work", "review", 2),
            ("review", "override", "implement", 1),
        ]
    );
    assert_eq!(
        statuses,
        vec![("open", "override", "in_progress", 1)],
        "the note is not a move"
    );
}

#[test]
fn plan_change_points_follow_a_task_through_open_progress_done_and_reopened() {
    let db = db();
    let a = new_task(&db, "task:a");
    let b = new_task(&db, "task:b");
    with(&db, move |c| {
        for id in [a, b] {
            c.execute(
                &format!("UPDATE items SET created_at = {ISO} WHERE id = ?2"),
                params![T0, id.get()],
            )
            .unwrap();
        }
        status_move(c, a, T0 + MIN, Some("open"), "in_progress", None);
        status_move(
            c,
            a,
            T0 + 2 * MIN,
            Some("in_progress"),
            "needs_review",
            None,
        );
        status_move(c, a, T0 + 3 * MIN, Some("needs_review"), "done", None);
        status_move(c, a, T0 + 4 * MIN, Some("done"), "open", None);
        status_move(c, b, T0 + 4 * MIN, Some("open"), "cancelled", None);
    });
    let points = db.read(move |c| plan_points(c, &[a, b])).unwrap();
    let got: Vec<(i64, u32, u32, u32, u32)> = points
        .iter()
        .map(|p| (p.at_ms - T0, p.open, p.in_progress, p.done, p.cancelled))
        .collect();
    assert_eq!(
        got,
        vec![
            (0, 2, 0, 0, 0),
            (MIN, 1, 1, 0, 0),
            // needs_review is still in progress: no point of its own.
            (3 * MIN, 1, 0, 1, 0),
            (4 * MIN, 1, 0, 0, 1),
        ]
    );
}

#[test]
fn a_long_history_pages_by_cursor_and_loses_nothing() {
    let db = db();
    let a = new_task(&db, "task:a");
    with(&db, move |c| {
        for i in 0..(PAGE_CAP + 20) {
            let i = i64::try_from(i).unwrap();
            // Pairs at the same millisecond, so the cursor must break ties by id.
            status_move(c, a, T0 + i / 2, Some("open"), "open", None);
        }
    });
    let first = db.read(|c| task(c, "task:a", None)).unwrap();
    assert_eq!(first.events.len(), PAGE_CAP);
    let next = first.next.clone().unwrap();
    let second = db.read(move |c| task(c, "task:a", Some(&next))).unwrap();
    assert_eq!(second.events.len(), 20);
    assert_eq!(second.next, None);
    let mut ids: Vec<i64> = first
        .events
        .iter()
        .chain(&second.events)
        .map(|e| e.id)
        .collect();
    let n = ids.len();
    ids.dedup();
    assert_eq!(ids.len(), n);
    assert_eq!(n, PAGE_CAP + 20);
    // A row no machine has (`move`, open -> open) is on the timeline but is not a move.
    assert!(
        first.visited_status.is_empty(),
        "{:?}",
        first.visited_status
    );
}

#[test]
fn a_malformed_cursor_or_session_is_refused() {
    assert!(page(Vec::<Event>::new(), Some("nope")).is_err());
    assert!(page(Vec::<Event>::new(), Some("1.bogus.2")).is_err());
    let db = db();
    assert!(db.read(|c| session(c, "not a session", None, T0)).is_err());
    assert!(db.read(|c| task(c, "task:missing", None)).is_err());
}

#[test]
fn a_registry_events_id_does_not_move_when_another_process_is_seen() {
    use crate::claude_session::HolderRow;
    let row = |pid: &str, seen_at: i64| HolderRow {
        session: S1.to_owned(),
        pid: pid.to_owned(),
        instance: "h".to_owned(),
        cwd: "/w".to_owned(),
        started_at: Some(T0),
        process_started_at: Some(T0),
        // Which process a start came from, so the ids can be checked against it.
        start_source: Some(format!("started by {pid}")),
        seen_at,
        ended_at: None,
        end_reason: None,
        has_inbox: false,
    };
    // The registry lists the most recently seen first: the same two processes, seen in turn.
    let before = super::registry_events(&[row("7", 2), row("9", 1)]);
    let after = super::registry_events(&[row("9", 3), row("7", 2)]);
    let ids = |es: &[Event]| {
        es.iter()
            .map(|e| (e.id, e.detail.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&before), ids(&after));
}

#[test]
fn a_sessions_pages_read_each_source_to_a_page_and_lose_nothing_across_them() {
    let db = db();
    let a = new_task(&db, "task:a");
    let b = new_task(&db, "task:b");
    let n = PAGE_CAP + 150;
    with(&db, move |c| {
        registry(c, S1, T0 - MIN, None);
        bind(c, S1, "agent-x", b);
        let owner = format!("session:12@{S1}:/tmp/wt");
        for i in 0..n {
            let at = T0 + i64::try_from(i / 3).unwrap();
            // Two sources interleaved in time, with ties, and the other session's rows between.
            status_move(c, a, at, Some("open"), "open", Some(&owner));
            phase_move(
                c,
                b,
                at,
                Some("implement"),
                "review",
                "swarm-implementer@agent-x",
            );
            status_move(
                c,
                a,
                at,
                Some("open"),
                "open",
                Some(&format!("session:3@{S2}:/w")),
            );
        }
    });
    let mut seen = Vec::new();
    let mut after: Option<String> = None;
    let mut pages = 0;
    loop {
        let cursor = after.clone();
        let p = db
            .read(move |c| session(c, S1, cursor.as_deref(), T0))
            .unwrap();
        assert!(p.events.len() <= PAGE_CAP);
        pages += 1;
        seen.extend(p.events.iter().map(|e| (e.at_ms, e.source, e.id)));
        // Every page heads with the session's whole summary, not the page's.
        assert_eq!(
            p.summary.last_event_ms,
            Some(T0 + i64::try_from((n - 1) / 3).unwrap())
        );
        match p.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    assert!(pages >= 3, "{pages}");
    let mut sorted = seen.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(seen, sorted, "in order, and nothing twice");
    // The registry start, and both of S1's sources in full; none of S2's.
    assert_eq!(seen.len(), 1 + 2 * n);
    let overview = db.read(|c| sessions(c, T0)).unwrap();
    let s1 = overview.sessions.iter().find(|s| s.session == S1).unwrap();
    assert_eq!(
        s1.last_event_ms,
        Some(T0 + i64::try_from((n - 1) / 3).unwrap())
    );
}

#[test]
fn a_tasks_reads_search_their_item_index_and_need_no_sort() {
    use super::{review_sql, status_sql, workflow_sql, Rows};
    let db = db();
    let id = new_task(&db, "task:a");
    let plans = db
        .read(move |c| {
            let mut out = Vec::new();
            for (sql, index) in [
                (status_sql(Rows::Task(id)), "idx_task_transitions_item"),
                (
                    workflow_sql(Rows::Task(id)),
                    "idx_workflow_transitions_item",
                ),
                (review_sql(Rows::Task(id)), "idx_reviews_item"),
            ] {
                let mut stmt = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
                let detail: Vec<String> = stmt
                    .query_map([id.get()], |r| r.get::<_, String>(3))?
                    .collect::<rusqlite::Result<_>>()?;
                out.push((index, detail.join(" | ")));
            }
            Ok(out)
        })
        .unwrap();
    for (index, plan) in plans {
        assert!(
            plan.contains(&format!("USING INDEX {index} (item_id=?)")),
            "the task read searches {index}: {plan}"
        );
        assert!(!plan.contains("TEMP B-TREE"), "and needs no sort: {plan}");
    }
}

#[test]
fn a_refused_observation_is_on_the_timeline_and_not_a_move_while_its_declared_self_loop_is() {
    use crate::lifecycle::{apply, TaskEvent, TaskFacts};
    use crate::transition::{observed, perform, Labels};
    use jkb_fsm::Fact;
    use jkb_types::TaskStatus;
    let db = db();
    let a = new_task(&db, "task:a");
    db.write_txn("test", move |c, m| {
        crate::task::set_status(c, m, a, TaskStatus::Done)?;
        let done = TaskFacts {
            status: TaskStatus::Done,
            open_subtasks: Fact::No,
            ..TaskFacts::default()
        };
        // The same landing seen again, proven: the declared done -> done row moves.
        let proven = TaskFacts {
            landed_elsewhere: Fact::Yes,
            ..done.clone()
        };
        let moved = perform(
            c,
            m,
            a,
            &proven,
            TaskEvent::ObservedLanded,
            &Labels::default(),
        )?;
        assert!(matches!(moved, jkb_fsm::Outcome::Moved { .. }), "{moved:?}");
        // Seen again, unproven: refused, and recorded under the same name and the same states.
        let unproven = TaskFacts {
            landed_elsewhere: Fact::Unknown,
            ..done
        };
        let refused = apply(&unproven, TaskEvent::ObservedLanded);
        assert!(observed(c, m, a, &unproven, &refused, &Labels::default())?);
        Ok(())
    })
    .unwrap();
    let t = db.read(|c| task(c, "task:a", None)).unwrap();
    let rows: Vec<(&str, bool)> = t
        .events
        .iter()
        .filter(|e| e.source == Source::Status && e.event == "observed_landed")
        .map(|e| (e.event.as_str(), e.refused))
        .collect();
    assert_eq!(
        rows,
        vec![("observed_landed", false), ("observed_landed", true)]
    );
    let moves: Vec<(&str, &str, &str, u32)> = t
        .visited_status
        .iter()
        .map(|v| (v.from.as_str(), v.event.as_str(), v.to.as_str(), v.count))
        .collect();
    assert_eq!(
        moves,
        vec![
            ("open", "override", "done", 1),
            ("done", "observed_landed", "done", 1)
        ],
        "the refusal is not counted"
    );
}

/// A run request `session` filed at `at`, finished with `exit` (or still pending with `None`).
fn run_request(
    c: &Connection,
    session: &str,
    at: i64,
    task: Option<ItemId>,
    argv: &str,
    exit: Option<i64>,
) {
    let finished = exit.is_some();
    c.execute(
        "INSERT INTO exec_requests (created_at, expires_at, session, role, task_id, target, dir,
                                    dir_side, argv, reason, timeout_ms, state, runner, started_at,
                                    ended_at, exit_status, outcome)
         VALUES (?1, ?1 + 1, ?2, 'implementer', ?3, 'host', '/r', 'host', ?4, 'the gate', 1000,
                 CASE WHEN ?6 THEN 'finished' ELSE 'pending' END,
                 CASE WHEN ?6 THEN 'operator' END, CASE WHEN ?6 THEN ?1 END,
                 CASE WHEN ?6 THEN ?1 + 90000 END, ?5, CASE WHEN ?6 THEN 'exited' END)",
        params![at, session, task.map(ItemId::get), argv, exit, finished],
    )
    .unwrap();
}

/// The design prompt `session` was launched with, recorded at `at`.
fn launched(db: &Db, session: &str, at: i64) {
    let session = session.to_owned();
    db.write_txn("test", move |c, m| {
        let id = crate::item::upsert(
            c,
            m,
            &crate::item::NewItem {
                uid: format!("prompt:{session}"),
                kind: "design_prompt".to_owned(),
                content: Some("Fix the argv root".to_owned()),
                content_hash: None,
                mime: None,
            },
        )?;
        let metadata = serde_json::json!({
            "design": "design:d", "session": session, "cwd": "/r", "launch": "discuss",
            "quote": "the passage"
        });
        c.execute(
            &format!("UPDATE items SET metadata = ?2, created_at = {ISO} WHERE id = ?3"),
            params![at, metadata.to_string(), id.get()],
        )?;
        Ok(())
    })
    .unwrap();
}

#[test]
fn a_newest_page_carries_the_sessions_runs_and_prompt_and_an_oldest_page_does_not() {
    use super::session_newest;
    let db = db();
    let a = new_task(&db, "task:a");
    launched(&db, S1, T0 - MIN);
    with(&db, move |c| {
        registry(c, S1, T0 - 2 * MIN, None);
        claim_as(c, a, &format!("session:12@{S1}:/tmp/wt"), T0);
        run_request(
            c,
            S1,
            T0 + MIN,
            Some(a),
            r#"["./scripts/check.sh"]"#,
            Some(1),
        );
        run_request(c, S1, T0 + 2 * MIN, None, r#"["git","push"]"#, None);
        // Another session's run is not this one's.
        run_request(c, S2, T0 + 3 * MIN, None, r#"["ls"]"#, Some(0));
    });
    let page = db.read(|c| session_newest(c, S1, None, T0)).unwrap();
    let kinds: Vec<(Source, &str)> = page
        .events
        .iter()
        .map(|e| (e.source, e.event.as_str()))
        .collect();
    assert_eq!(
        kinds,
        vec![
            (Source::Exec, "pending"),
            (Source::Exec, "finished"),
            (Source::Claim, "claimed"),
            (Source::Prompt, "discuss"),
            (Source::Session, "start"),
        ],
        "newest first, every source"
    );
    let ran = &page.events[1];
    assert_eq!(
        ran.argv.as_deref(),
        Some(&["./scripts/check.sh".to_owned()][..])
    );
    assert_eq!(
        (ran.outcome.as_deref(), ran.exit),
        (Some("exited"), Some(1))
    );
    assert_eq!(ran.duration_ms, Some(90_000), "from its start to its end");
    assert_eq!(
        page.events[0].duration_ms, None,
        "a pending run has not run"
    );
    assert_eq!(ran.task.as_deref(), Some("task:a"));
    assert_eq!(ran.reason.as_deref(), Some("the gate"));
    assert!(!ran.refused);
    let prompt = &page.events[3];
    assert_eq!(prompt.design.as_deref(), Some("design:d"));
    assert_eq!(prompt.quote.as_deref(), Some("the passage"));
    assert_eq!(prompt.detail.as_deref(), Some("Fix the argv root"));
    assert_eq!(page.next, None);
    assert_eq!(page.tasks.first().map(|t| t.uid.as_str()), Some("task:a"));

    // An oldest-first page keeps its five sources: a client paging that way predates the others.
    let old = db.read(|c| session(c, S1, None, T0)).unwrap();
    assert!(old
        .events
        .iter()
        .all(|e| !matches!(e.source, Source::Exec | Source::Prompt)));
    let wire = serde_json::to_value(&old.events).unwrap();
    assert!(
        wire.as_array()
            .unwrap()
            .iter()
            .all(|e| e.get("argv").is_none() && e.get("design").is_none()),
        "the added fields are absent where they do not apply: {wire}"
    );
}

#[test]
fn a_refused_run_is_marked_refused_with_its_reason_as_outcome() {
    use super::session_newest;
    let db = db();
    with(&db, move |c| {
        c.execute(
            "INSERT INTO exec_requests (created_at, expires_at, session, role, target, dir, dir_side,
                                        argv, reason, timeout_ms, state, refuse_reason)
             VALUES (?1, ?1, ?2, 'implementer', 'container', '/r', 'container', '[\"make\"]', 'r',
                     1000, 'refused', 'tree_changed')",
            params![T0, S1],
        )
        .unwrap();
    });
    let page = db.read(|c| session_newest(c, S1, None, T0)).unwrap();
    let e = &page.events[0];
    assert!(e.refused);
    assert_eq!(e.outcome.as_deref(), Some("tree_changed"));
    assert_eq!(e.exit, None);
}

#[test]
fn a_newest_first_history_pages_before_its_cursor_and_loses_nothing() {
    use super::session_newest;
    let db = db();
    let a = new_task(&db, "task:a");
    let b = new_task(&db, "task:b");
    let n = PAGE_CAP + 150;
    launched(&db, S1, T0 - MIN);
    with(&db, move |c| {
        registry(c, S1, T0 - MIN, None);
        bind(c, S1, "agent-x", b);
        let owner = format!("session:12@{S1}:/tmp/wt");
        for i in 0..n {
            let at = T0 + i64::try_from(i / 3).unwrap();
            // Three sources interleaved in time, with ties, and the other session's rows between.
            status_move(c, a, at, Some("open"), "open", Some(&owner));
            phase_move(
                c,
                b,
                at,
                Some("implement"),
                "review",
                "swarm-implementer@agent-x",
            );
            if i % 2 == 0 {
                run_request(c, S1, at, None, r#"["true"]"#, Some(0));
            }
            status_move(
                c,
                a,
                at,
                Some("open"),
                "open",
                Some(&format!("session:3@{S2}:/w")),
            );
            run_request(c, S2, at, None, r#"["false"]"#, Some(1));
        }
    });
    let mut seen = Vec::new();
    let mut before: Option<String> = None;
    let mut pages = 0;
    loop {
        let cursor = before.clone();
        let p = db
            .read(move |c| session_newest(c, S1, cursor.as_deref(), T0))
            .unwrap();
        assert!(p.events.len() <= PAGE_CAP);
        pages += 1;
        seen.extend(p.events.iter().map(|e| (e.at_ms, e.source, e.id)));
        match p.next {
            Some(next) => before = Some(next),
            None => break,
        }
    }
    assert!(pages >= 3, "{pages}");
    let mut sorted = seen.clone();
    sorted.sort_by(|x, y| y.cmp(x));
    sorted.dedup();
    assert_eq!(seen, sorted, "newest first, and nothing twice");
    // The registry start and the prompt, both logged sources in full, S1's runs; none of S2's.
    assert_eq!(seen.len(), 2 + 2 * n + n.div_ceil(2));
    // The first page heads with the newest events.
    assert_eq!(seen[0].0, T0 + i64::try_from((n - 1) / 3).unwrap());

    // A first paint's short page: at most 100 events, and paging on from its cursor (short pages or
    // full ones) reads exactly the full read's events, in order, with no gap and no repeat.
    for later in [100, PAGE_CAP] {
        let mut short = Vec::new();
        let mut before: Option<String> = None;
        let mut first = true;
        loop {
            let cursor = before.clone();
            let limit = if first { 100 } else { later };
            let p = db
                .read(move |c| super::session_newest_limited(c, S1, cursor.as_deref(), limit, T0))
                .unwrap();
            assert!(p.events.len() <= limit, "{} > {limit}", p.events.len());
            if first {
                assert!(p.next.is_some(), "a short first page has more after it");
            }
            first = false;
            short.extend(p.events.iter().map(|e| (e.at_ms, e.source, e.id)));
            match p.next {
                Some(next) => before = Some(next),
                None => break,
            }
        }
        assert_eq!(short, seen, "paged on by {later}");
    }
}

#[test]
fn a_newest_page_refuses_a_malformed_cursor_or_session() {
    use super::session_newest;
    let db = db();
    assert!(db
        .read(|c| session_newest(c, S1, Some("nope"), T0))
        .is_err());
    assert!(db
        .read(|c| session_newest(c, "not a session", None, T0))
        .is_err());
}

// ---- a noisy registry folds --------------------------------------------------------------------

const SEC: i64 = 1000;

/// One registry row of `session`, its own process `pid`.
fn process(c: &Connection, session: &str, pid: usize, started: i64, ended: Option<i64>) {
    c.execute(
        "INSERT INTO claude_sessions (session, pid, instance, cwd, started_at, start_source, seen_at,
                                      ended_at, end_reason)
         VALUES (?1, ?2, 'h', '/w', ?3, 'startup', ?3, ?4, CASE WHEN ?4 IS NULL THEN NULL ELSE 'other' END)",
        params![session, pid.to_string(), started, ended],
    )
    .unwrap();
}

/// How many process starts and ends `events` stand for, the folded runs counted in full.
fn starts_and_ends(events: &[Event]) -> (u32, u32) {
    let mut out = (0, 0);
    for e in events.iter().filter(|e| e.source == Source::Session) {
        match (e.event.as_str(), e.processes) {
            ("start", None) => out.0 += 1,
            ("end", None) => out.1 += 1,
            (PROCESSES_EVENT, Some(p)) => {
                out.0 += p.started;
                out.1 += p.ended;
            }
            other => panic!("an unexpected registry event {other:?}"),
        }
    }
    out
}

#[test]
fn a_noisy_registry_folds_so_the_newest_page_shows_every_run_and_the_prompt() {
    use super::session_newest;
    let db = db();
    // The prompt sits between the second and third processes.
    launched(&db, S1, T0 + 17 * SEC);
    with(&db, move |c| {
        for i in 0..1000 {
            let at = T0 + i64::try_from(i).unwrap() * 10 * SEC;
            process(c, S1, i, at, Some(at + 5 * SEC));
        }
        // Five runs spread through the session's life, each between two processes.
        for k in 0..5 {
            run_request(
                c,
                S1,
                T0 + (k * 200 + 100) * 10 * SEC + 7 * SEC,
                None,
                r#"["true"]"#,
                Some(0),
            );
        }
    });
    let page = db.read(|c| session_newest(c, S1, None, T0)).unwrap();
    let runs = page
        .events
        .iter()
        .filter(|e| e.source == Source::Exec)
        .count();
    assert_eq!(runs, 5, "every run on the first page");
    assert!(page.events.iter().any(|e| e.source == Source::Prompt));
    assert_eq!(page.next, None, "the whole history fits one page");
    // Runs of registry events between them fold: two thousand events into a handful.
    assert!(page.events.len() < 20, "{}", page.events.len());
    assert_eq!(starts_and_ends(&page.events), (1000, 1000), "nothing lost");
    let newest = &page.events[0];
    assert_eq!(newest.event, PROCESSES_EVENT);
    let p = newest.processes.unwrap();
    assert_eq!(p.last_ms, T0 + 999 * 10 * SEC + 5 * SEC);
    assert_eq!(
        newest.at_ms, p.last_ms,
        "a fold is placed at its newest event"
    );
    assert_eq!(p.first_ms, T0 + 901 * 10 * SEC, "back to the newest run");
    assert_eq!((p.started, p.ended), (99, 99));
    assert_eq!(newest.actor.as_deref(), Some(S1));
    // On the wire: the counts, and a detail an older app shows as it is.
    let wire = serde_json::to_value(newest).unwrap();
    assert_eq!(wire["processes"]["started"], 99);
    assert_eq!(wire["detail"], "99 process starts and 99 ends");
}

#[test]
fn a_lone_start_and_end_pair_is_not_folded() {
    use super::session_newest;
    let db = db();
    let a = new_task(&db, "task:a");
    with(&db, move |c| {
        process(c, S1, 1, T0, Some(T0 + MIN));
        claim_as(c, a, &format!("session:12@{S1}:/tmp/wt"), T0 + 2 * MIN);
    });
    for page in [
        db.read(|c| session_newest(c, S1, None, T0)).unwrap(),
        db.read(|c| session(c, S1, None, T0)).unwrap(),
    ] {
        let mut kinds: Vec<(Source, String)> = page
            .events
            .iter()
            .map(|e| (e.source, e.event.clone()))
            .collect();
        kinds.sort();
        assert_eq!(
            kinds,
            vec![
                (Source::Session, "end".to_owned()),
                (Source::Session, "start".to_owned()),
                (Source::Claim, "claimed".to_owned()),
            ]
        );
        assert!(page.events.iter().all(|e| e.processes.is_none()));
        let wire = serde_json::to_value(&page.events).unwrap();
        assert!(
            wire.as_array()
                .unwrap()
                .iter()
                .all(|e| e.get("processes").is_none()),
            "absent where it does not apply: {wire}"
        );
    }
}

#[test]
fn only_a_run_of_three_or_more_registry_events_folds() {
    let ev = |at: i64, source: Source, id: i64, event: &str| Event::bare(at, source, id, event);
    let oldest_first = vec![
        ev(1, Source::Session, 0, "start"),
        ev(2, Source::Session, 1, "end"),
        ev(3, Source::Claim, 9, "claimed"),
        ev(4, Source::Session, 2, "start"),
        ev(5, Source::Session, 3, "end"),
        ev(6, Source::Session, 4, "start"),
    ];
    let folded = fold_processes(oldest_first);
    let names: Vec<&str> = folded.iter().map(|p| p.event.event.as_str()).collect();
    assert_eq!(names, ["start", "end", "claimed", PROCESSES_EVENT]);
    let run = &folded[3];
    assert_eq!(
        run.event.key(),
        (6, Source::Session, 4),
        "keyed at its newest"
    );
    assert_eq!(
        run.edge,
        (6, Source::Session, 4),
        "oldest first, its edge is its newest"
    );
    let p = run.event.processes.unwrap();
    assert_eq!((p.started, p.ended, p.first_ms, p.last_ms), (2, 1, 4, 6));
    // Newest first, the edge a cursor takes is the run's oldest member.
    let newest_first = vec![
        ev(6, Source::Session, 4, "start"),
        ev(5, Source::Session, 3, "end"),
        ev(4, Source::Session, 2, "start"),
        ev(3, Source::Claim, 9, "claimed"),
    ];
    let folded = fold_processes(newest_first);
    assert_eq!(folded.len(), 2);
    assert_eq!(folded[0].event.key(), (6, Source::Session, 4));
    assert_eq!(folded[0].edge, (4, Source::Session, 2));
}

/// A session with more logged events than a page, and registry runs of every length between them:
/// the starts and ends it holds.
fn noisy_session(db: &Db, n: usize) -> (u32, u32) {
    let a = new_task(db, "task:a");
    with(db, move |c| {
        let owner = format!("session:12@{S1}:/tmp/wt");
        let mut pid = 0;
        for i in 0..n {
            let at = T0 + i64::try_from(i).unwrap() * MIN;
            status_move(c, a, at, Some("open"), "open", Some(&owner));
            // Between this move and the next: five processes (a run of ten), one start and end (a
            // pair), a lone start, or nothing.
            let rows = match i % 7 {
                0 => 5,
                3 | 5 => 1,
                _ => 0,
            };
            for r in 0..rows {
                let started = at + (r + 1) * SEC;
                let ended = (i % 7 != 5).then_some(started + 30 * SEC);
                process(c, S1, pid, started, ended);
                pid += 1;
            }
        }
    });
    let mut want = (0, 0);
    for i in 0..n {
        match i % 7 {
            0 => want = (want.0 + 5, want.1 + 5),
            3 => want = (want.0 + 1, want.1 + 1),
            5 => want.0 += 1,
            _ => {}
        }
    }
    want
}

#[test]
fn folded_pages_in_both_directions_never_repeat_or_drop_an_event() {
    use super::session_newest;
    let db = db();
    let n = 2 * PAGE_CAP + 37;
    let want = noisy_session(&db, n);
    for newest in [true, false] {
        let mut seen: Vec<Event> = Vec::new();
        let mut cursor: Option<String> = None;
        let mut pages = 0;
        loop {
            let at = cursor.clone();
            let p = db
                .read(move |c| {
                    if newest {
                        session_newest(c, S1, at.as_deref(), T0)
                    } else {
                        session(c, S1, at.as_deref(), T0)
                    }
                })
                .unwrap();
            assert!(p.events.len() <= PAGE_CAP);
            pages += 1;
            seen.extend(p.events);
            match p.next {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        assert!(pages >= 3, "{pages}");
        // Every key strictly in the page direction: no event twice, and no run read again.
        let keys: Vec<_> = seen.iter().map(Event::key).collect();
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        if newest {
            sorted.reverse();
        }
        sorted.dedup();
        assert_eq!(keys, sorted, "newest first: {newest}");
        let moves = seen.iter().filter(|e| e.source == Source::Status).count();
        assert_eq!(moves, n, "every move, newest first: {newest}");
        assert_eq!(starts_and_ends(&seen), want, "newest first: {newest}");
        assert!(seen.iter().any(|e| e.event == PROCESSES_EVENT));
        // A pair and a lone start are shown as they are.
        assert!(seen
            .iter()
            .any(|e| e.event == "end" && e.processes.is_none()));
    }
}

#[test]
fn a_page_ending_on_a_fold_resumes_past_the_whole_run() {
    use super::session_newest;
    let db = db();
    let a = new_task(&db, "task:a");
    // A page less one of moves either side of a run of five processes: in either direction the first
    // page is those moves and the fold, cut there.
    let side = PAGE_CAP - 1;
    with(&db, move |c| {
        let owner = format!("session:12@{S1}:/tmp/wt");
        for i in 0..=2 * side {
            let at = T0 + i64::try_from(i).unwrap() * MIN;
            if i == side {
                for r in 0..5 {
                    let started = at + (r + 1) * SEC;
                    process(
                        c,
                        S1,
                        usize::try_from(r).unwrap(),
                        started,
                        Some(started + 30 * SEC),
                    );
                }
            } else {
                status_move(c, a, at, Some("open"), "open", Some(&owner));
            }
        }
    });
    for newest in [true, false] {
        let read = |cursor: Option<String>| {
            db.read(move |c| {
                if newest {
                    session_newest(c, S1, cursor.as_deref(), T0)
                } else {
                    session(c, S1, cursor.as_deref(), T0)
                }
            })
            .unwrap()
        };
        let first = read(None);
        assert_eq!(first.events.len(), PAGE_CAP, "newest first: {newest}");
        let last = first.events.last().unwrap();
        assert_eq!(last.event, PROCESSES_EVENT, "newest first: {newest}");
        let second = read(first.next.clone());
        assert!(
            second.events.iter().all(|e| e.source == Source::Status),
            "the run is not read again, newest first: {newest}"
        );
        assert_eq!(second.events.len(), side, "newest first: {newest}");
        assert_eq!(second.next, None);
        assert_eq!(starts_and_ends(&first.events), (5, 5));
    }
}

/// Each actor's newest status and workflow event is read from its V058 index alone: a scan of the
/// index in actor order, never the table and never a sort.
#[test]
fn the_newest_event_reads_scan_only_their_index() {
    let plans = db()
        .read(|c| {
            let mut out = Vec::new();
            for (source, sql) in super::last_event_reads() {
                let rows: Vec<String> = c
                    .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?
                    .query_map([], |r| r.get::<_, String>(3))?
                    .collect::<rusqlite::Result<_>>()?;
                out.push((source, rows));
            }
            Ok(out)
        })
        .unwrap();
    for (source, index) in [
        (Source::Status, "idx_task_transitions_agent_at"),
        (Source::Workflow, "idx_workflow_transitions_actor_at"),
    ] {
        let plan = &plans.iter().find(|(s, _)| *s == source).unwrap().1;
        assert!(
            plan.iter()
                .any(|d| d.contains(&format!("USING COVERING INDEX {index}"))),
            "{source:?} does not scan {index} alone: {plan:#?}"
        );
        assert!(
            !plan.iter().any(|d| d.contains("TEMP B-TREE")),
            "{source:?} sorts its rows: {plan:#?}"
        );
    }
}

/// The plan of `sql`, every parameter bound NULL (the plan does not depend on the values).
fn plan_of(db: &Db, sql: String) -> Vec<String> {
    db.read(move |c| {
        let mut stmt = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
        let nulls = std::iter::repeat_n(rusqlite::types::Null, stmt.parameter_count());
        let rows = stmt
            .query_map(rusqlite::params_from_iter(nulls), |r| r.get::<_, String>(3))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
    .unwrap()
}

/// Every held claim is read through the claimed index, never a scan of `items` (whose rows carry
/// every item's content before `claimant_id`), and one item's claim by its rowid.
#[test]
fn held_claims_reads_only_the_claimed_index() {
    let db = db();
    let all = plan_of(&db, super::held_all_sql());
    assert!(
        all.iter()
            .any(|d| d.contains("USING INDEX idx_items_claimed")),
        "every held claim does not read idx_items_claimed: {all:#?}"
    );
    assert!(
        !all.iter().any(|d| d.contains("SCAN items")),
        "every held claim scans items: {all:#?}"
    );
    let one = plan_of(&db, super::held_one_sql());
    assert!(
        one.iter().any(|d| d.contains("USING INTEGER PRIMARY KEY")),
        "one item's claim is not a rowid search: {one:#?}"
    );
}

/// The split into two statements keeps the answer: every claim in id order, whatever order the
/// claims were made in, with the same fields; one item's claim is its row or nothing.
#[test]
fn held_claims_order_and_rows_are_unchanged() {
    let db = db();
    let a = new_task(&db, "task:held-a");
    let b = new_task(&db, "task:held-b");
    let free = new_task(&db, "task:held-free");
    let c_ = new_task(&db, "task:held-c");
    let free2 = new_task(&db, "task:held-free2");
    // Claimed in the order c, a, b: neither id order nor creation order.
    with(&db, move |c| {
        claim_as(c, c_, "agent:three", T0);
        claim_as(c, a, "agent:one", T0 + MIN);
        claim_as(c, b, "agent:two", T0 + 2 * MIN);
    });
    let (all, one_a, one_free) = db
        .read(move |c| {
            Ok((
                super::held_claims(c, None)?,
                super::held_claims(c, Some(a))?,
                super::held_claims(c, Some(free))?,
            ))
        })
        .unwrap();
    let rows: Vec<(ItemId, &str, &str, Option<i64>)> = all
        .iter()
        .map(|h| (h.id, h.uid.as_str(), h.owner.as_str(), h.at_ms))
        .collect();
    assert_eq!(
        rows,
        vec![
            (a, "task:held-a", "agent:one", Some(T0 + MIN)),
            (b, "task:held-b", "agent:two", Some(T0 + 2 * MIN)),
            (c_, "task:held-c", "agent:three", Some(T0)),
        ]
    );
    assert!(!rows.iter().any(|r| r.0 == free || r.0 == free2));
    assert_eq!(one_a.len(), 1);
    assert_eq!(
        (one_a[0].id, one_a[0].owner.as_str(), one_a[0].at_ms),
        (a, "agent:one", Some(T0 + MIN))
    );
    assert!(one_free.is_empty());
}

/// **The session's run requests are read through `exec_requests_session`**: a newest-first page,
/// first or after a cursor, searches the session index, and never walks `idx_exec_requests_created`
/// (exec migration V4) backward, which gives the page's order unsorted but reads every session's
/// requests to find this one's. Without the session index the plan changes, so the pin can fail.
#[test]
fn a_sessions_run_requests_search_the_session_index_and_not_the_time_index() {
    let db = db();
    let pages = [None, Some((T0, Source::Exec, 7))].map(|before| {
        super::exec_sql(super::Rows::Newest {
            session: S1,
            before,
            limit: 50,
        })
    });
    let (with, without) = db
        .read(move |c| {
            let plan = |sql: &str| crate::tracer::plan_lines(c, sql).unwrap();
            let with: Vec<Vec<String>> = pages.iter().map(|sql| plan(sql)).collect();
            c.execute_batch("DROP INDEX exec_requests_session;")?;
            let without: Vec<Vec<String>> = pages.iter().map(|sql| plan(sql)).collect();
            Ok((with, without))
        })
        .unwrap();
    for (plan, without) in with.iter().zip(&without) {
        assert!(
            plan.iter().any(|l| l.starts_with("SEARCH e USING ")
                && l.ends_with("INDEX exec_requests_session (session=?)")),
            "the page does not search the session index: {plan:#?}"
        );
        assert!(
            !plan.iter().any(|l| l.contains("idx_exec_requests_created")),
            "the page walks the time index: {plan:#?}"
        );
        assert_ne!(
            plan, without,
            "the plan does not change without the session index, so its pin proves nothing"
        );
    }
}

#[test]
fn every_rows_shape_samples_itself() {
    use super::{Rows, RowsShape};
    for &s in RowsShape::ALL {
        assert_eq!(s.sample().shape(), s, "{s:?}'s sample is another shape");
    }
    assert_eq!(Rows::every().len(), RowsShape::ALL.len());
}
