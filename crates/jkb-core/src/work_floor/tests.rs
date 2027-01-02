//! The Work floor: the verdict's precedence, lanes keyed by repository, the stage a legacy task sits
//! in, the agents drawn on a card, the short-circuit's cost, and the full read's.

use rusqlite::{params, Connection};

use super::{
    floor, seq, verdict, Basis, ClaimSignal, Floor, FloorAnswer, FloorAsk, Signals, Stage, Verdict,
    WhyHere, STUCK_AFTER_MS, WORKING_WITHIN_MS,
};
use crate::location::set_facet;
use crate::task::{create, NewTask, Under};
use crate::timeline::LiveAgent;
use crate::Db;
use jkb_types::ItemId;

const T0: i64 = 1_800_000_000_000;
const S1: &str = "11111111-aaaa-4bbb-8ccc-000000000001";
const S2: &str = "22222222-aaaa-4bbb-8ccc-000000000002";
const ISO: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', ?1 / 1000.0, 'unixepoch')";

// ---- the verdict ----------------------------------------------------------------------------------

fn agent() -> Signals {
    Signals {
        agent: true,
        ended: false,
        in_tool_call: false,
        grew_at_ms: None,
        waiting_on_operator: false,
        last_active_ms: None,
        claim: ClaimSignal::Live,
    }
}

#[test]
fn the_verdict_takes_the_first_rule_that_matches() {
    let now = T0;
    let v = |s: Signals| verdict(&s, now);
    // 1. Ended wins over everything, a growing transcript included.
    assert_eq!(
        v(Signals {
            ended: true,
            in_tool_call: true,
            grew_at_ms: Some(now),
            ..agent()
        }),
        Some((Verdict::Stopped, Basis::Steps))
    );
    // 2. A live ticket is working, whatever the transcript says.
    assert_eq!(
        v(Signals {
            in_tool_call: true,
            grew_at_ms: Some(now - STUCK_AFTER_MS * 2),
            ..agent()
        }),
        Some((Verdict::Working, Basis::ToolCall))
    );
    // 3. Growth within the window is working, by the transcript.
    assert_eq!(
        v(Signals {
            grew_at_ms: Some(now - WORKING_WITHIN_MS + 1),
            waiting_on_operator: true,
            ..agent()
        }),
        Some((Verdict::Working, Basis::Transcript))
    );
    // 4. Waiting on the operator, once quiet.
    assert_eq!(
        v(Signals {
            grew_at_ms: Some(now - WORKING_WITHIN_MS),
            waiting_on_operator: true,
            ..agent()
        }),
        Some((Verdict::WaitingOnYou, Basis::Steps))
    );
    // 5. Quiet, up to the stuck bound.
    assert_eq!(
        v(Signals {
            grew_at_ms: Some(now - STUCK_AFTER_MS + 1),
            ..agent()
        }),
        Some((Verdict::Quiet, Basis::Transcript))
    );
    // 6. Past it with a claim: stuck?; without one, still quiet.
    assert_eq!(
        v(Signals {
            grew_at_ms: Some(now - STUCK_AFTER_MS),
            ..agent()
        }),
        Some((Verdict::Stuck, Basis::Transcript))
    );
    assert_eq!(
        v(Signals {
            grew_at_ms: Some(now - STUCK_AFTER_MS),
            claim: ClaimSignal::None,
            ..agent()
        }),
        Some((Verdict::Quiet, Basis::Transcript))
    );
    // 7. No agent: the claim decides, and no claim draws nobody.
    let nobody = Signals {
        agent: false,
        ..agent()
    };
    assert_eq!(
        v(Signals {
            claim: ClaimSignal::Ended,
            ..nobody
        }),
        Some((Verdict::Abandoned, Basis::Claim))
    );
    assert_eq!(v(nobody), Some((Verdict::HeldIdle, Basis::Claim)));
    assert_eq!(
        v(Signals {
            claim: ClaimSignal::None,
            ..nobody
        }),
        None
    );
}

/// With no transcript reading, the recorded steps stand in for rules 3, 5 and 6, and say so.
#[test]
fn with_no_pulse_the_verdict_falls_back_to_recorded_steps() {
    let now = T0;
    assert_eq!(
        verdict(
            &Signals {
                last_active_ms: Some(now - 10),
                ..agent()
            },
            now
        ),
        Some((Verdict::Working, Basis::Steps))
    );
    assert_eq!(
        verdict(
            &Signals {
                last_active_ms: Some(now - WORKING_WITHIN_MS * 2),
                ..agent()
            },
            now
        ),
        Some((Verdict::Quiet, Basis::Steps))
    );
    assert_eq!(
        verdict(
            &Signals {
                last_active_ms: Some(now - STUCK_AFTER_MS * 2),
                ..agent()
            },
            now
        ),
        Some((Verdict::Stuck, Basis::Steps))
    );
}

// ---- fixtures -------------------------------------------------------------------------------------

fn db() -> Db {
    Db::open_in_memory().unwrap()
}

/// A task in `repo`, landing on `onto` when it is given, at `status`.
fn task(db: &Db, uid: &str, repo: &str, onto: Option<&str>, status: &str) -> ItemId {
    let (uid, repo, onto, status) = (
        uid.to_owned(),
        repo.to_owned(),
        onto.map(str::to_owned),
        status.to_owned(),
    );
    db.write_txn("t", move |c, m| {
        let id = create(c, m, &NewTask::new(uid.clone(), uid, Under::inbox_of("t")))?;
        set_facet(c, m, id, "repo", &repo)?;
        c.execute(
            "UPDATE items SET status = ?2 WHERE id = ?1",
            params![id.get(), status],
        )?;
        if let Some(onto) = onto {
            target(c, id, &onto, T0 - 1000);
        }
        Ok(id)
    })
    .unwrap()
}

fn target(c: &Connection, id: ItemId, onto: &str, at: i64) {
    c.execute(
        &format!(
            "INSERT INTO task_transitions (txn_id, item_id, at, event, from_status, to_status, onto)
             VALUES ('x', ?2, {ISO}, 'start', 'open', 'in_progress', ?3)"
        ),
        params![at, id.get(), onto],
    )
    .unwrap();
}

fn phase(c: &Connection, id: ItemId, to: &str, at: i64) {
    c.execute(
        &format!(
            "INSERT INTO workflow_transitions (txn_id, item_id, at, event, from_phase, to_phase, role, actor)
             VALUES ('x', ?2, {ISO}, 'approve', NULL, ?3, 'operator', 'operator')"
        ),
        params![at, id.get(), to],
    )
    .unwrap();
}

fn with(db: &Db, f: impl FnOnce(&Connection) + Send + 'static) {
    db.write_txn("t", move |c, _| {
        f(c);
        Ok(())
    })
    .unwrap();
}

fn claim(c: &Connection, id: ItemId, session: &str, at: i64) {
    c.execute(
        &format!("UPDATE items SET claimant_id = ?2, claimed_at = {ISO} WHERE id = ?3"),
        params![at, format!("claude-session:{session}"), id.get()], // harness-leak: a claim's owner as a session records it
    )
    .unwrap();
}

/// The session registry's table.
const REGISTRY: &str = "claude_sessions"; // harness-leak: the registry table the fixture fills

fn registry(c: &Connection, session: &str, started: i64, ended: Option<i64>) {
    c.execute(
        &format!("INSERT INTO {REGISTRY} (session, pid, instance, cwd, started_at, start_source, seen_at, \
             process_started_at, ended_at, end_reason) \
         VALUES (?1, '7', 'h', '/w', ?2, 'startup', ?2, ?2, ?3, CASE WHEN ?3 IS NULL THEN NULL ELSE 'other' END)"),
        params![session, started, ended],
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

fn active(c: &Connection, session: &str, agent: &str, kind: &str, at: i64) {
    c.execute(
        "INSERT INTO claude_subagent_activity (session, agent_id, agent_type, started_at, last_active, last_seen) VALUES (?1, ?2, ?3, ?4, ?4, ?4)", // harness-leak: the subagent table the fixture fills
        params![session, agent, kind, at],
    )
    .unwrap();
}

fn ended(c: &Connection, session: &str, agent: &str, at: i64) {
    c.execute(
        "INSERT INTO claude_subagent_ends (session, agent_id, ended_at) VALUES (?1, ?2, ?3)", // harness-leak: the subagent ends table the fixture fills
        params![session, agent, at],
    )
    .unwrap();
}

fn read(db: &Db, ask: FloorAsk, live: Vec<LiveAgent>, now: i64) -> Floor {
    match db.read(move |c| floor(c, &ask, &live, now)).unwrap() {
        FloorAnswer::Floor(f) => *f,
        FloorAnswer::Unchanged { .. } => panic!("asked for no seq, answered unchanged"),
    }
}

fn card<'a>(f: &'a Floor, uid: &str) -> (&'a str, &'a str, &'a super::Card) {
    for r in &f.repos {
        for l in &r.lanes {
            for c in [
                &l.stages.design,
                &l.stages.waiting,
                &l.stages.building,
                &l.stages.review,
                &l.stages.ready,
                &l.stages.landing,
            ]
            .into_iter()
            .flatten()
            {
                if c.uid == uid {
                    return (&r.repo, &l.branch, c);
                }
            }
        }
    }
    panic!("{uid} is on no lane: {f:#?}")
}

// ---- lanes ----------------------------------------------------------------------------------------

/// Two repositories each with a `fleet/deps` are two lanes, each under its repository.
#[test]
fn a_lane_is_a_repository_and_a_branch() {
    let db = db();
    task(&db, "task:a", "repo-a", Some("fleet/deps"), "in_progress");
    task(&db, "task:b", "repo-b", Some("fleet/deps"), "in_progress");
    task(&db, "task:c", "repo-b", Some("fleet/next"), "open");
    let f = read(&db, FloorAsk::default(), vec![], T0);
    let lanes: Vec<(String, String)> = f
        .repos
        .iter()
        .flat_map(|r| r.lanes.iter().map(|l| (l.repo.clone(), l.branch.clone())))
        .collect();
    assert_eq!(lanes.len(), 3, "{lanes:?}");
    assert!(lanes.contains(&("repo-a".into(), "fleet/deps".into())));
    assert!(lanes.contains(&("repo-b".into(), "fleet/deps".into())));
    assert_eq!(card(&f, "task:a").0, "repo-a");
    assert_eq!(card(&f, "task:b").0, "repo-b");
    // A repository filter keeps only its own.
    let only = read(
        &db,
        FloorAsk {
            repos: vec!["repo-a".into()],
            ..FloorAsk::default()
        },
        vec![],
        T0,
    );
    assert_eq!(only.repos.len(), 1);
    assert_eq!(only.repos[0].repo, "repo-a");
}

/// Finished work is never a card: it is the lane's 24-hour count, with its titles for the hover.
#[test]
fn finished_work_is_a_count_never_a_card() {
    let db = db();
    task(&db, "task:open", "repo-a", Some("fleet/x"), "in_progress");
    let done = task(&db, "task:done", "repo-a", Some("fleet/x"), "done");
    let old = task(&db, "task:old", "repo-a", Some("fleet/x"), "done");
    let gone = task(&db, "task:gone", "repo-a", Some("fleet/x"), "cancelled");
    with(&db, move |c| {
        for (id, to, at) in [
            (old, "done", T0 - super::LANDED_WINDOW_MS - 5),
            (done, "done", T0 - 60_000),
            (gone, "cancelled", T0 - 30_000),
        ] {
            c.execute(
                &format!(
                    "INSERT INTO task_transitions (txn_id, item_id, at, event, from_status, to_status)
                     VALUES ('x', ?2, {ISO}, 'land', 'in_progress', ?3)"
                ),
                params![at, id.get(), to],
            )
            .unwrap();
        }
    });
    let f = read(&db, FloorAsk::default(), vec![], T0);
    let lane = &f.repos[0].lanes[0];
    assert_eq!(lane.landed_24h, 1, "the one landed within the day");
    assert_eq!(lane.cancelled_24h, 1);
    assert_eq!(lane.landed_recent[0].uid, "task:done");
    let all: Vec<&str> = [
        &lane.stages.design,
        &lane.stages.waiting,
        &lane.stages.building,
        &lane.stages.review,
        &lane.stages.ready,
        &lane.stages.landing,
    ]
    .into_iter()
    .flatten()
    .map(|c| c.uid.as_str())
    .collect();
    assert_eq!(all, vec!["task:open"], "finished rows are never returned");
}

/// What landed in the day is also named by destination, a lane's or not, so the app can say what
/// reached trunk: a task landed straight onto `main` counts there though `main` is no lane.
#[test]
fn landings_are_named_by_destination_lane_or_not() {
    let db = db();
    task(&db, "task:open", "repo-a", Some("fleet/x"), "in_progress");
    let on_lane = task(&db, "task:lane", "repo-a", Some("fleet/x"), "done");
    let on_trunk = task(&db, "task:trunk", "repo-a", Some("main"), "done");
    with(&db, move |c| {
        for id in [on_lane, on_trunk] {
            c.execute(
                &format!(
                    "INSERT INTO task_transitions (txn_id, item_id, at, event, from_status, to_status)
                     VALUES ('x', ?2, {ISO}, 'land', 'in_progress', 'done')"
                ),
                params![T0 - 60_000, id.get()],
            )
            .unwrap();
        }
    });
    let f = read(&db, FloorAsk::default(), vec![], T0);
    let r = &f.repos[0];
    let lanes: Vec<&str> = r.lanes.iter().map(|l| l.branch.as_str()).collect();
    assert_eq!(
        lanes,
        ["fleet/x"],
        "main holds nothing open, so it is no lane"
    );
    let by: Vec<(&str, usize, &str)> = r
        .landed_onto
        .iter()
        .map(|l| (l.onto.as_str(), l.count, l.recent[0].uid.as_str()))
        .collect();
    assert_eq!(by, [("fleet/x", 1, "task:lane"), ("main", 1, "task:trunk")]);
    // No landing has been recorded on the lane, so CI has nothing to say of it.
    assert_eq!(r.lanes[0].ci, None);
}

/// A legacy task whose status is ahead of its phase sits where its status says: `needs_review` in
/// design is in review, `in_progress` in design is being built. A task at landable is ready.
#[test]
#[allow(clippy::many_single_char_names)] // one task a stage, named by its stage's initial
fn the_stage_follows_a_status_ahead_of_its_phase() {
    let db = db();
    let r = task(&db, "task:r", "repo-a", Some("fleet/x"), "needs_review");
    let b = task(&db, "task:b", "repo-a", Some("fleet/x"), "in_progress");
    let d = task(&db, "task:d", "repo-a", Some("fleet/x"), "open");
    let l = task(&db, "task:l", "repo-a", Some("fleet/x"), "needs_review");
    let w = task(&db, "task:w", "repo-a", Some("fleet/x"), "open");
    with(&db, move |c| {
        phase(c, r, "design", T0 - 500);
        phase(c, b, "design", T0 - 500);
        phase(c, d, "design", T0 - 500);
        phase(c, l, "landable", T0 - 500);
        phase(c, w, "implement", T0 - 500);
    });
    let f = read(&db, FloorAsk::default(), vec![], T0);
    assert_eq!(card(&f, "task:r").2.stage, Stage::Review);
    assert_eq!(card(&f, "task:b").2.stage, Stage::Building);
    assert_eq!(card(&f, "task:d").2.stage, Stage::Design);
    assert_eq!(card(&f, "task:l").2.stage, Stage::Ready);
    assert_eq!(card(&f, "task:w").2.stage, Stage::Waiting);
    assert_eq!(card(&f, "task:w").2.stage_since_ms, Some(T0 - 500));
}

/// A reviewer subagent bound to a task is drawn on its card even though no claim names it; a bound
/// agent that has stopped is drawn stopped; a claim of an ended session with nobody on it is
/// abandoned.
#[test]
fn bound_agents_are_drawn_on_their_cards() {
    let db = db();
    let r = task(&db, "task:r", "repo-a", Some("fleet/x"), "needs_review");
    let s = task(&db, "task:s", "repo-a", Some("fleet/x"), "in_progress");
    let a = task(&db, "task:a", "repo-a", Some("fleet/x"), "in_progress");
    with(&db, move |c| {
        registry(c, S1, T0 - 10_000, None);
        registry(c, S2, T0 - 20_000, Some(T0 - 5_000));
        bind(c, S1, "rev1", r);
        active(c, S1, "rev1", "jkb-reviewer", T0 - 2_000);
        bind(c, S1, "imp1", s);
        active(c, S1, "imp1", "jkb-implementer", T0 - 9_000);
        ended(c, S1, "imp1", T0 - 1_000);
        claim(c, a, S2, T0 - 15_000);
    });
    let live = vec![LiveAgent {
        session: S1.into(),
        agent_id: Some("rev1".into()),
        agent_type: Some("jkb-reviewer".into()),
        minted_by: 0,
    }];
    let f = read(&db, FloorAsk::default(), live, T0);
    let rc = card(&f, "task:r").2;
    assert_eq!(rc.stage, Stage::Review);
    assert_eq!(rc.workers.len(), 1, "{rc:#?}");
    assert_eq!(rc.workers[0].agent_id.as_deref(), Some("rev1"));
    assert_eq!(rc.workers[0].verdict, Verdict::Working);
    assert_eq!(rc.workers[0].basis, Basis::ToolCall);
    let sc = card(&f, "task:s").2;
    assert_eq!(sc.workers[0].verdict, Verdict::Stopped, "{sc:#?}");
    let ac = card(&f, "task:a").2;
    assert_eq!(ac.workers[0].verdict, Verdict::Abandoned, "{ac:#?}");
    assert_eq!(ac.workers[0].session, S2);
}

/// A claimed card names its claim's owner, so a view can release that one claim; an unclaimed one none.
#[test]
fn a_claimed_card_names_its_claimant() {
    let db = db();
    let held = task(&db, "task:held", "repo-a", Some("fleet/x"), "in_progress");
    task(&db, "task:free", "repo-a", Some("fleet/x"), "open");
    with(&db, move |c| {
        registry(c, S1, T0 - 10_000, None);
        claim(c, held, S1, T0 - 5_000);
    });
    let f = read(&db, FloorAsk::default(), vec![], T0);
    let owner = format!("claude-session:{S1}"); // harness-leak: a claim's owner as a session records it
    assert_eq!(
        card(&f, "task:held").2.claimant.as_deref(),
        Some(owner.as_str())
    );
    assert_eq!(card(&f, "task:free").2.claimant, None);
}

/// A session's floor holds only its own work, each card saying why; its tasks with no land target are
/// "not on a branch yet"; what its agents let go is "released".
#[test]
fn a_sessions_floor_says_why_each_card_is_on_it() {
    let db = db();
    let held = task(&db, "task:held", "repo-a", Some("fleet/x"), "in_progress");
    let bound = task(&db, "task:bound", "repo-a", Some("fleet/x"), "in_progress");
    let loose = task(&db, "task:loose", "repo-a", None, "open");
    let let_go = task(&db, "task:let-go", "repo-a", Some("fleet/x"), "in_progress");
    task(&db, "task:other", "repo-a", Some("fleet/x"), "in_progress");
    with(&db, move |c| {
        registry(c, S1, T0 - 10_000, None);
        claim(c, held, S1, T0 - 5_000);
        claim(c, loose, S1, T0 - 5_000);
        bind(c, S1, "imp1", bound);
        active(c, S1, "imp1", "jkb-implementer", T0 - 2_000);
        bind(c, S1, "imp0", let_go);
        active(c, S1, "imp0", "jkb-implementer", T0 - 9_000);
        ended(c, S1, "imp0", T0 - 8_000);
    });
    let f = read(
        &db,
        FloorAsk {
            session: Some(S1.into()),
            ..FloorAsk::default()
        },
        vec![],
        T0,
    );
    assert_eq!(card(&f, "task:held").2.why_here, Some(WhyHere::Held));
    assert_eq!(card(&f, "task:bound").2.why_here, Some(WhyHere::Bound));
    let repo = &f.repos[0];
    assert_eq!(repo.unbranched.len(), 1);
    assert_eq!(repo.unbranched[0].uid, "task:loose");
    assert_eq!(repo.released.len(), 1);
    assert_eq!(repo.released[0].uid, "task:let-go");
    let on_lanes: Vec<&str> = repo
        .lanes
        .iter()
        .flat_map(|l| l.stages.building.iter().map(|c| c.uid.as_str()))
        .collect();
    assert!(!on_lanes.contains(&"task:other"), "another session's work");
}

/// A task whose branch is another lane's records the order between the two lanes.
#[test]
fn a_lane_that_lands_on_another_says_so() {
    let db = db();
    let a = task(&db, "task:a", "repo-a", Some("fleet/group"), "in_progress");
    let b = task(&db, "task:b", "repo-a", Some("fleet/next"), "in_progress");
    db.write_txn("t", move |c, m| {
        set_facet(c, m, a, "branch", "swarm/a")?;
        set_facet(c, m, b, "branch", "fleet/group")
    })
    .unwrap();
    let f = read(&db, FloorAsk::default(), vec![], T0);
    let group = f.repos[0]
        .lanes
        .iter()
        .find(|l| l.branch == "fleet/group")
        .unwrap();
    let onto = group.onto_lane.as_ref().expect("an order");
    assert_eq!(onto.branch, "fleet/next");
}

// ---- cost -----------------------------------------------------------------------------------------

/// A re-read of an unchanged floor runs exactly two statements, the changelog's and the pulse table's
/// `max()`, each answered from its b-tree's end rather than a scan, and nothing else.
#[test]
fn the_unchanged_answer_costs_only_two_indexed_lookups() {
    use std::sync::{Arc, Mutex};

    use rusqlite::trace::{TraceEvent, TraceEventCodes};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jkb.db");
    let db = Db::open(&path).unwrap();
    task(&db, "task:a", "repo-a", Some("fleet/x"), "in_progress");
    drop(db);
    let registry = crate::in_tree_registry().unwrap();
    let mut conn = crate::db::open(&path, &registry).unwrap();
    let current = seq(&conn, &[], T0).unwrap();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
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
    let ask = FloorAsk {
        since_seq: Some(current.clone()),
        ..FloorAsk::default()
    };
    let answer = floor(&crate::Conn::new(&conn, &registry), &ask, &[], T0).unwrap();
    conn.trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>)
        .unwrap();
    assert_eq!(answer, FloorAnswer::Unchanged { unchanged: current });
    let ran = seen.lock().unwrap().clone();
    assert_eq!(ran.len(), 2, "the short-circuit read more: {ran:#?}");
    for sql in &ran {
        let plan: Vec<String> = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(
            plan.iter().all(|d| !d.starts_with("SCAN")),
            "`{sql}` scans: {plan:#?}"
        );
    }
    // And a moved clock bucket, a write, or a new live ticket is a new sequence.
    assert_ne!(
        seq(&conn, &[], T0 + super::SEQ_BUCKET_MS).unwrap(),
        seq(&conn, &[], T0).unwrap()
    );
    let ticket = LiveAgent {
        session: S1.into(),
        agent_id: None,
        agent_type: None,
        minted_by: 0,
    };
    assert_ne!(
        seq(&conn, &[ticket], T0).unwrap(),
        seq(&conn, &[], T0).unwrap()
    );
}

/// The full read over a 5,000-task store whose open work is a few hundred tasks answers within the
/// design's 50 ms (in a release build; a debug build is held to ten times that).
#[test]
fn the_full_read_is_cheap_on_a_large_store() {
    let db = db();
    db.write_txn("t", move |c, m| {
        for i in 0..5_000 {
            let uid = format!("task:t{i}");
            let id = create(c, m, &NewTask::new(uid.clone(), uid, Under::inbox_of("t")))?;
            let repo = if i % 2 == 0 { "repo-a" } else { "repo-b" };
            set_facet(c, m, id, "repo", repo)?;
            let status = if i % 25 == 0 { "in_progress" } else { "done" };
            c.execute(
                "UPDATE items SET status = ?2 WHERE id = ?1",
                params![id.get(), status],
            )?;
            target(c, id, &format!("fleet/lane{}", i % 7), T0 - 2 * 86_400_000);
        }
        Ok(())
    })
    .unwrap();
    // Warm the statement cache, as a daemon's long-lived reader is.
    read(&db, FloorAsk::default(), vec![], T0);
    let started = std::time::Instant::now();
    let f = read(&db, FloorAsk::default(), vec![], T0);
    let took = started.elapsed();
    let cards: usize = f
        .repos
        .iter()
        .flat_map(|r| &r.lanes)
        .map(|l| l.stages.building.len() + l.stages.waiting.len() + l.stages.design.len())
        .sum();
    assert_eq!(cards, 200);
    let budget = if cfg!(debug_assertions) { 500 } else { 50 };
    assert!(
        took.as_millis() < budget,
        "the floor took {took:?} over 5,000 tasks (budget {budget} ms)"
    );
}

// ---- the pulse it reads ---------------------------------------------------------------------------

/// A pulse marks a transcript grown, at its modification time, only when its size or time moved; a
/// repeat refreshes only when it was seen. Every write moves the table's newest rowid, which is what
/// the short-circuit reads; and the rows go with their session.
#[test]
fn a_pulse_marks_growth_only_when_the_transcript_moved() {
    use crate::claude_session::{pulse, Pulse}; // harness-leak: the registry's pulse store
    let db = db();
    let p = |size: u64, mtime_ms: i64| Pulse {
        session: S1.to_owned(),
        agent_id: Some("ab12".to_owned()),
        size,
        mtime_ms,
    };
    let row =
        |db: &Db| {
            db.read(|c| {
                Ok(c.query_row(
                "SELECT grew_at_ms, seen_at_ms, (SELECT max(rowid) FROM session_transcript_pulse) \
                   FROM session_transcript_pulse",
                [],
                |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)),
            )?)
            })
            .unwrap()
        };
    let first = p(10, T0);
    db.write_txn("t", move |c, m| pulse(c, m, &[first], T0 + 1))
        .unwrap();
    let (grew, seen, r1) = row(&db);
    assert_eq!((grew, seen), (Some(T0), T0 + 1));
    let same = p(10, T0);
    db.write_txn("t", move |c, m| pulse(c, m, &[same], T0 + 2))
        .unwrap();
    let (grew, seen, r2) = row(&db);
    assert_eq!((grew, seen), (Some(T0), T0 + 2), "unmoved: grew_at kept");
    assert!(r2 > r1, "every write moves the newest rowid");
    let grown = p(20, T0 + 5);
    db.write_txn("t", move |c, m| pulse(c, m, &[grown], T0 + 6))
        .unwrap();
    assert_eq!(row(&db).0, Some(T0 + 5));
    let bad = Pulse {
        agent_id: Some(String::new()),
        ..p(1, 1)
    };
    assert!(db
        .write_txn("t", move |c, m| pulse(c, m, &[bad], T0))
        .is_err());
}

// ---- retired branches -----------------------------------------------------------------------------

/// A staging branch recorded as sharing no history with trunk is never a live lane, whatever is open
/// on it: its tasks are named under the repository's retired branches, and a namesake in another
/// repository, or a branch whose history was never read, stays a lane.
#[test]
fn an_unrelated_history_branch_never_draws_as_a_live_lane() {
    use crate::branch_history::{record, History};
    let db = db();
    task(
        &db,
        "task:old-build",
        "repo-a",
        Some("fleet/old"),
        "in_progress",
    );
    task(
        &db,
        "task:old-review",
        "repo-a",
        Some("fleet/old"),
        "needs_review",
    );
    task(&db, "task:new", "repo-a", Some("fleet/next"), "in_progress");
    task(
        &db,
        "task:other",
        "repo-b",
        Some("fleet/old"),
        "in_progress",
    );
    task(
        &db,
        "task:unread",
        "repo-a",
        Some("fleet/unread"),
        "in_progress",
    );
    db.write_txn("t", |c, m| {
        record(
            c,
            m,
            "repo-a",
            "fleet/old",
            "main",
            History::Unrelated,
            T0 - 5,
        )?;
        record(
            c,
            m,
            "repo-a",
            "fleet/next",
            "main",
            History::Shared,
            T0 - 5,
        )
    })
    .unwrap();
    let f = read(&db, FloorAsk::default(), vec![], T0);
    let a = f.repos.iter().find(|r| r.repo == "repo-a").unwrap();
    let live: Vec<&str> = a.lanes.iter().map(|l| l.branch.as_str()).collect();
    assert!(!live.contains(&"fleet/old"), "{live:?}");
    assert!(
        live.contains(&"fleet/next") && live.contains(&"fleet/unread"),
        "{live:?}"
    );
    assert_eq!(a.retired.len(), 1, "{:?}", a.retired);
    assert_eq!(a.retired[0].branch, "fleet/old");
    assert_eq!(a.retired[0].read_at_ms, T0 - 5);
    let open: Vec<&str> = a.retired[0].open.iter().map(|t| t.uid.as_str()).collect();
    assert_eq!(open, ["task:old-build", "task:old-review"]);
    let b = f.repos.iter().find(|r| r.repo == "repo-b").unwrap();
    assert_eq!(b.lanes.len(), 1);
    assert!(b.retired.is_empty());
    // Recording the fact is a write, so a floor read before it is not current after it.
    let before = db.read(|c| seq(c, &[], T0)).unwrap();
    db.write_txn("t", |c, m| {
        record(
            c,
            m,
            "repo-a",
            "fleet/unread",
            "main",
            History::Unrelated,
            T0,
        )
    })
    .unwrap();
    assert_ne!(db.read(|c| seq(c, &[], T0)).unwrap(), before);
}
