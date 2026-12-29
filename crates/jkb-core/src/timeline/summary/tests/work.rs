//! A coordinating session's work: its groups, the work rung of its name, and the grouped activity
//! reads that keep its summary fast.

use rusqlite::{params, Connection};

use super::{bind, claim, db, hint, new_task, one, registry, rename, with, ISO, MIN, S1, S2, T0};
use crate::claude_session;
use crate::design;
use crate::location::{set_facet, FACET_BRANCH};
use crate::task::{create, NewTask};
use crate::timeline::summary::{self as summary, name_for_notification, SessionName};
use jkb_types::ItemId;

/// Record where `id`'s work lands (and its PR), as `task.start` and `jkb pr` do.
fn landing(c: &Connection, m: &crate::WriteMeta, id: ItemId, onto: &str, pr: Option<i64>) {
    use crate::transition::{self, Labels};
    transition::note(
        c,
        m,
        id,
        &crate::lifecycle::TaskFacts::default(),
        &Labels {
            onto: Some(onto.to_owned()),
            pr_number: pr,
            ..Labels::default()
        },
    )
    .unwrap();
}

/// Finish `id` and hold its claim again at `at`: a finished task the session still claims (a terminal
/// status releases the claim, so this is the claim taken again).
fn done_but_held(c: &Connection, m: &crate::WriteMeta, id: ItemId, at: i64) {
    crate::task::set_status(c, m, id, jkb_types::TaskStatus::Done).unwrap();
    claim(c, id, S1, at);
}

/// A hold's group is decided once, in Rust: its swarm lead, else its branch, else the task alone. A
/// subagent bound to the lead is named on every other task of the group (`group_agents`), never as
/// bound to them (`bound_agents` keeps meaning "bound to this task").
#[test]
fn a_holds_group_is_its_lead_else_its_branch_else_itself_and_names_the_leads_agents() {
    let db = db();
    let lead = new_task(&db, "task:lead", "Lead");
    let member = new_task(&db, "task:member", "Member");
    let branched = new_task(&db, "task:branched", "Branched");
    let alone = new_task(&db, "task:alone", "Alone");
    with(&db, move |c, m| {
        for (i, id) in [lead, member, branched, alone].into_iter().enumerate() {
            claim(c, id, S1, T0 + i64::try_from(i).unwrap() * MIN);
        }
        for id in [lead, member] {
            set_facet(c, m, id, summary::FACET_SWARM_LEAD, "task:lead").unwrap();
        }
        set_facet(c, m, branched, FACET_BRANCH, "feat/b").unwrap();
        bind(c, S1, "impl-1", lead);
        // Another session's subagent bound to the lead is not this session's.
        bind(c, S2, "impl-9", lead);
    });
    let card = one(&db, hint(S1), Vec::new());
    let got: Vec<(&str, &str, Vec<&str>, Vec<&str>)> = card
        .holds
        .iter()
        .map(|h| {
            (
                h.uid.as_str(),
                h.group.as_str(),
                h.bound_agents.iter().map(String::as_str).collect(),
                h.group_agents.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("task:lead", "lead:task:lead", vec!["impl-1"], vec![]),
            ("task:member", "lead:task:lead", vec![], vec!["impl-1"]),
            ("task:branched", "branch:feat/b", vec![], vec![]),
            ("task:alone", "task:task:alone", vec![], vec![]),
        ]
    );
    // Absent from the wire when there is none; an older answer reads as empty.
    let json = serde_json::to_value(&card.holds[0]).unwrap();
    assert!(json.get("group_agents").is_none(), "{json}");
    assert_eq!(json["group"], "lead:task:lead");
    let mut old = json;
    old.as_object_mut().unwrap().remove("group");
    let back: summary::Hold = serde_json::from_value(old).unwrap();
    assert_eq!((back.group.as_str(), back.group_agents.len()), ("", 0));
}

/// A session whose claimed tasks fall in two or more groups is named by its work: where its open work
/// lands, with the newest PR landing there; open work's landing branch wins over finished work's;
/// with nothing open, the newest claim's. One group keeps the task name, and the operator's name still
/// wins.
#[test]
fn a_session_coordinating_two_groups_is_named_by_where_its_work_lands() {
    let db = db();
    let a = new_task(&db, "task:a", "Group A");
    let b = new_task(&db, "task:b", "Group B");
    let a2 = new_task(&db, "task:a2", "Group A, second");
    with(&db, move |c, m| {
        registry(c, S1, T0);
        claim(c, a, S1, T0);
        claim(c, a2, S1, T0 + MIN);
        for id in [a, a2] {
            set_facet(c, m, id, summary::FACET_SWARM_LEAD, "task:a").unwrap();
        }
    });
    // One group: the task rung, as before.
    assert!(matches!(
        one(&db, hint(S1), Vec::new()).name,
        SessionName::Task { more: 1, .. }
    ));

    with(&db, move |c, m| {
        claim(c, b, S1, T0 + 2 * MIN);
        landing(c, m, a, "fleet/batch", Some(80));
        landing(c, m, b, "fleet/batch", None);
        landing(c, m, a2, "fleet/batch", Some(87));
        done_but_held(c, m, a, T0);
    });
    let card = one(&db, hint(S1), Vec::new());
    assert_eq!(
        card.name,
        SessionName::Work {
            onto: Some("fleet/batch".into()),
            pr: Some(87),
            plan: None,
            groups: 2,
            open: 2,
        }
    );
    assert_eq!(
        card.name.label(|_| String::new()),
        "fleet/batch (PR #87) · 2 of 2 groups open"
    );
    // A notification is subtitled by the same name.
    assert_eq!(
        db.read(|c| name_for_notification(c, S1, T0))
            .unwrap()
            .as_deref(),
        Some("fleet/batch (PR #87) · 2 of 2 groups open")
    );

    // Open work's landing branch wins over finished work's, even when the finished claim is newer.
    let late = new_task(&db, "task:late", "Finished later");
    with(&db, move |c, m| {
        claim(c, late, S1, T0 + 9 * MIN);
        landing(c, m, late, "fleet/finished", Some(99));
        done_but_held(c, m, late, T0 + 9 * MIN);
    });
    let card = one(&db, hint(S1), Vec::new());
    assert!(
        matches!(&card.name, SessionName::Work { onto: Some(o), pr: Some(87), groups: 3, open: 2, .. }
            if o == "fleet/batch"),
        "{:?}",
        card.name
    );
    // Nothing open: the newest claimed hold's landing branch.
    with(&db, move |c, m| {
        done_but_held(c, m, a2, T0 + MIN);
        done_but_held(c, m, b, T0 + 2 * MIN);
    });
    let card = one(&db, hint(S1), Vec::new());
    assert!(
        matches!(&card.name, SessionName::Work { onto: Some(o), pr: Some(99), open: 0, .. }
            if o == "fleet/finished"),
        "{:?}",
        card.name
    );
    assert_eq!(
        card.name.label(|_| String::new()),
        "fleet/finished (PR #99) · 3 groups"
    );

    // The operator's name still wins.
    rename(&db, S1, "My batch");
    assert_eq!(
        one(&db, hint(S1), Vec::new()).name,
        SessionName::Operator {
            name: "My batch".into()
        }
    );
}

/// With no landing branch recorded, the plan the claimed tasks share names the session; a repo's Open
/// work triage plan, where unplanned tasks wait, never does (two inbox tasks keep the task name).
#[test]
fn a_session_with_no_landing_branch_is_named_by_the_plan_its_work_shares() {
    use crate::task::Under;
    let db = db();
    let x = new_task(&db, "task:x", "Inbox x");
    let y = new_task(&db, "task:y", "Inbox y");
    with(&db, move |c, _| {
        claim(c, x, S2, T0);
        claim(c, y, S2, T0 + MIN);
    });
    assert!(matches!(
        one(&db, hint(S2), Vec::new()).name,
        SessionName::Task { more: 1, .. }
    ));

    let step = db
        .write_txn("test", |c, m| {
            let d = design::create(
                c,
                m,
                "jkb",
                "Sessions",
                "Body.",
                &design::Author::operator(),
            )?
            .uid;
            let p = crate::plan::create(c, m, &d, "Sessions feedback", &["one".to_owned()])?;
            Ok(crate::item::id_for_uid(c, &p.steps[0].uid)?.expect("step"))
        })
        .unwrap();
    let mk = |uid: &'static str| {
        db.write_txn("test", move |c, m| {
            create(c, m, &NewTask::new(uid, uid, Under::Parent(step)))
        })
        .unwrap()
    };
    let (p, q) = (mk("task:p"), mk("task:q"));
    with(&db, move |c, _| {
        claim(c, p, S1, T0);
        claim(c, q, S1, T0 + MIN);
    });
    let card = one(&db, hint(S1), Vec::new());
    match &card.name {
        SessionName::Work {
            onto: None,
            pr: None,
            plan: Some(plan),
            groups: 2,
            open: 2,
        } => assert_eq!(plan.title, "Sessions feedback"),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        card.name.label(|_| String::new()),
        "Plan: Sessions feedback · 2 of 2 groups open"
    );
}

/// What `newest` and `principal_type` — the per-agent reads `Activity` replaced — answer for the main
/// agent and each of `agents` in `session`, against what the grouped reads answer.
fn activity_matches_reference(c: &Connection, session: &str, agents: &[String]) {
    let activity = summary::Activity::read(c).unwrap();
    assert_eq!(
        activity.main_newest(session),
        summary::newest(c, &format!("session:{session}"), None, session).unwrap(),
        "main agent of {session}"
    );
    for a in agents {
        assert_eq!(
            activity.agent_newest(session, a),
            summary::newest(c, "", Some(a), session).unwrap(),
            "newest of {a} in {session}"
        );
        assert_eq!(
            activity.agent_type(a),
            summary::principal_type(c, a).unwrap(),
            "type of {a}"
        );
    }
}

/// One row per entry in the source its first field names (workflow move, review round, status move,
/// run request), by the actor or agent id it names, in its session, at its time.
fn activity_rows(c: &Connection, task: ItemId, rows: &[(u8, String, String, i64)]) {
    for (i, (source, who, session, at)) in rows.iter().enumerate() {
        match source % 4 {
            0 => {
                c.execute(
                    &format!(
                        "INSERT INTO workflow_transitions (txn_id, item_id, at, event, from_phase,
                                                           to_phase, role, actor)
                         VALUES ('t', ?2, {ISO}, 'submit', 'implement', 'review', 'implementer', ?3)"
                    ),
                    params![at, task.get(), who],
                )
                .unwrap();
            }
            1 => {
                c.execute(
                    &format!(
                        "INSERT INTO review_rounds (ns, actor, recorded_at) VALUES (?2, ?3, {ISO})"
                    ),
                    params![at, format!("r/{i}"), who],
                )
                .unwrap();
            }
            2 => {
                c.execute(
                    &format!(
                        "INSERT INTO task_transitions (txn_id, item_id, at, event, from_status,
                                                       to_status, agent_id)
                         VALUES ('t', ?2, {ISO}, 'move', 'open', 'in_progress', ?3)"
                    ),
                    params![at, task.get(), who],
                )
                .unwrap();
            }
            _ => {
                // `-` files as the main agent; `<type>/<agent>` names a type, `<agent>` none.
                let (ty, agent) = match who.split_once('/') {
                    Some((t, a)) => (Some(t), a),
                    None => (None, who.as_str()),
                };
                c.execute(
                    "INSERT INTO exec_requests (created_at, expires_at, session, role, target, dir,
                                                dir_side, argv, reason, timeout_ms, state, agent_type)
                     VALUES (?1, ?1, ?2, 'implementer', 'container', '/r', 'container', ?4,
                             'r', 1000, 'pending', ?3)",
                    params![at, session, ty, format!("[\"x{i}\"]")],
                )
                .unwrap();
                if agent != "-" {
                    let id = c.last_insert_rowid();
                    c.execute(
                        "INSERT INTO exec_delivery (kind, request_id, agent_id, state)
                         VALUES ('exec_result', ?1, ?2, 'waiting')",
                        params![id, agent],
                    )
                    .unwrap();
                }
            }
        }
    }
}

/// The grouped activity reads answer exactly what the per-agent reads did, for named, untyped and
/// run-request-typed agents across all four sources, in two sessions.
#[test]
fn grouped_activity_reads_answer_what_the_per_agent_reads_did() {
    let db = db();
    let t = new_task(&db, "task:t", "T");
    let s1_main = format!("session:{S1}");
    let worktree = format!("session:12@{S1}:/tmp/wt");
    let shouted = format!("SESSION:3@{S1}:/x");
    let s1_claim = format!("claude-session:{S1}");
    let s1_sub = format!("claude-session:{S1}:a5");
    let s2_sub = format!("claude-session:{S2}:a1");
    let rows: Vec<(u8, String, String, i64)> = [
        (0, "implementer@a1", S1, 1),
        (0, "untyped@a2", S1, 2),
        (1, "reviewer@a2", S1, 3),
        (1, "reviewer@a3", S1, 9),
        (1, "@a4", S1, 4),
        (0, s1_main.as_str(), S1, 5),
        (2, worktree.as_str(), S1, 11),
        (2, shouted.as_str(), S1, 12),
        (2, s1_claim.as_str(), S1, 6),
        (2, s1_sub.as_str(), S1, 13),
        (2, "agent:a1", S1, 14),
        (2, s2_sub.as_str(), S2, 20),
        (3, "-", S1, 15),
        (3, "jkb-implementer/a6", S1, 16),
        (3, "a6", S2, 21),
        (3, "a1", S1, 17),
    ]
    .into_iter()
    .map(|(s, w, sess, at)| (s, w.to_owned(), sess.to_owned(), T0 + at * MIN))
    .collect();
    with(&db, move |c, _| activity_rows(c, t, &rows));
    let agents: Vec<String> = ["a1", "a2", "a3", "a4", "a5", "a6", "nobody"]
        .map(str::to_owned)
        .to_vec();
    db.read(move |c| {
        for s in [S1, S2] {
            activity_matches_reference(c, s, &agents);
        }
        // The fixture reaches every branch it means to: a type from a review round, an untyped
        // workflow move hiding a typed review, and the run-request types.
        let activity = summary::Activity::read(c)?;
        assert_eq!(activity.agent_type("a3").as_deref(), Some("reviewer"));
        assert_eq!(activity.agent_type("a2"), None);
        assert_eq!(activity.main_newest(S1), Some(T0 + 15 * MIN));
        Ok(())
    })
    .unwrap();
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(48))]

    /// Over random actors, agent ids and sessions, the grouped reads and the per-agent reads agree.
    #[test]
    fn grouped_activity_reads_agree_with_the_per_agent_reads(
        rows in proptest::collection::vec(
            (0u8..4, 0usize..6, 0usize..4, 0usize..2, 0i64..50),
            0..40,
        )
    ) {
        const AGENTS: [&str; 4] = ["a1", "a2", "x@y", "a3"];
        const SESSIONS: [&str; 2] = [S1, S2];
        let db = db();
        let t = new_task(&db, "task:t", "T");
        let rows: Vec<(u8, String, String, i64)> = rows
            .into_iter()
            .map(|(source, shape, agent, session, at)| {
                let (a, s) = (AGENTS[agent], SESSIONS[session]);
                let who = match (source % 4, shape) {
                    (3, 0) => "-".to_owned(),
                    (3, 1) => format!("untyped/{a}"),
                    (3, _) => a.to_owned(),
                    (2, 0) => format!("session:7@{s}:/w"),
                    (2, 1) => format!("claude-session:{s}"),
                    (2, 2) => format!("claude-session:{s}:{a}"),
                    (2, _) => format!("agent:{a}"),
                    (_, 0) => format!("session:{s}"),
                    (_, 1) => format!("untyped@{a}"),
                    (_, 2) => format!("@{a}"),
                    (_, _) => format!("t{shape}@{a}"),
                };
                (source, who, s.to_owned(), T0 + at * MIN)
            })
            .collect();
        with(&db, move |c, _| activity_rows(c, t, &rows));
        let agents: Vec<String> = AGENTS.map(str::to_owned).to_vec();
        db.read(move |c| {
            for s in SESSIONS {
                activity_matches_reference(c, s, &agents);
            }
            Ok(())
        })
        .unwrap();
    }
}

/// A workflow move on `id` at `at`, by `actor`.
fn moved(c: &Connection, id: ItemId, at: i64, event: &str, actor: &str) {
    c.execute(
        &format!(
            "INSERT INTO workflow_transitions (txn_id, item_id, at, event, from_phase, to_phase,
                                               role, actor)
             VALUES ('t', ?2, {ISO}, ?3, 'design_review', 'implement', 'operator', ?4)"
        ),
        params![at, id.get(), event, actor],
    )
    .unwrap();
}

/// A hold is earlier work only when the session does not claim it and nothing has happened on it
/// since the session's current process started (the coordinator's ruling, review round 1): a design
/// this process approved and one a finished designer just submitted stay the session's; a leftover
/// of an earlier process goes apart; a claimed task never does. An ended session is judged by its
/// last process.
#[test]
fn a_hold_is_earlier_only_when_untouched_since_the_current_process_started() {
    let db = db();
    let approved = new_task(&db, "task:approved", "Approved this process");
    let submitted = new_task(&db, "task:submitted", "Submitted by a finished designer");
    let leftover = new_task(&db, "task:leftover", "Left by an earlier process");
    let claimed = new_task(&db, "task:claimed", "Claimed by the coordinator");
    let start = LATER;
    with(&db, move |c, _| {
        // An earlier process, ended, then the current one.
        c.execute(
            "INSERT INTO claude_sessions (session, pid, instance, cwd, started_at, start_source,
                                          seen_at, ended_at, end_reason, process_started_at)
             VALUES (?1, '6', 'h', '/w', ?2, 'startup', ?3, ?3, 'exit', ?2)",
            params![S1, T0, T0 + 5 * MIN],
        )
        .unwrap();
        registry(c, S1, start);
        for (id, agent) in [(approved, "d1"), (submitted, "d2"), (leftover, "d3")] {
            bind(c, S1, agent, id);
            moved(
                c,
                id,
                T0 + MIN,
                "submit_design",
                &format!("swarm-designer@{agent}"),
            );
        }
        moved(
            c,
            approved,
            start + MIN,
            "approve_design",
            &format!("session:{S1}"),
        );
        moved(
            c,
            submitted,
            start + 2 * MIN,
            "submit_design",
            "swarm-designer@d2",
        );
        claim(c, claimed, S1, T0);
    });
    let card = one(&db, hint(S1), Vec::new());
    assert_eq!(
        card.process_started_ms,
        Some(start),
        "the live process's start"
    );
    let earlier: Vec<(&str, bool)> = card
        .holds
        .iter()
        .map(|h| (h.uid.as_str(), h.earlier))
        .collect();
    assert_eq!(
        earlier,
        [
            ("task:claimed", false),
            ("task:approved", false),
            ("task:submitted", false),
            ("task:leftover", true),
        ]
    );
    let leftover_hold = card
        .holds
        .iter()
        .find(|h| h.uid == "task:leftover")
        .unwrap();
    assert_eq!(leftover_hold.touched_ms, Some(T0 + MIN));
    let json = serde_json::to_value(&card.holds[0]).unwrap();
    assert!(json.get("earlier").is_none(), "absent when false: {json}");

    // An ended session is judged by its last process: everything since its start stays.
    with(&db, move |c, _| {
        c.execute(
            "UPDATE claude_sessions SET ended_at = ?2, end_reason = 'exit' WHERE session = ?1 AND pid = '7'",
            params![S1, start + 30 * MIN],
        )
        .unwrap();
    });
    let card = one(&db, hint(S1), Vec::new());
    assert_eq!(
        card.process_started_ms,
        Some(start),
        "the process that ended last"
    );
    assert!(card
        .holds
        .iter()
        .any(|h| h.uid == "task:leftover" && h.earlier));
    assert!(card
        .holds
        .iter()
        .any(|h| h.uid == "task:approved" && !h.earlier));

    // A session the registry holds no process of has no "since": nothing is earlier.
    let card = one(&db, hint(S2), Vec::new());
    assert_eq!(card.process_started_ms, None);
    assert!(card.holds.iter().all(|h| !h.earlier));
}

/// The current process's start in the earlier-work tests: far after anything a fixture's writes
/// stamp with the real clock (creating a task records its first transitions at "now"), so what the
/// fixture dates before it is before it on any day the tests run.
const LATER: i64 = 4_000_000_000_000;

/// **A compaction is not a new process.** The hook sends `session.started` for a compaction too, and
/// the registry's `started_at` moves to it; a design this process approved before compacting must
/// stay its work, so the process is judged by its first start. Written through the registry's own
/// start, not a fixture row, so the upsert is what is tested.
#[test]
fn a_compaction_keeps_what_the_process_did_before_it_in_the_tree() {
    let db = db();
    let approved = new_task(&db, "task:approved", "Approved before the compaction");
    let leftover = new_task(&db, "task:leftover", "Left by an earlier process");
    with(&db, move |c, m| {
        let proc_ = claude_session::Process {
            session: S1,
            pid: "7",
            instance: "h",
        };
        claude_session::started(c, m, &proc_, "/w", "startup", LATER).unwrap();
        for (id, agent) in [(approved, "d1"), (leftover, "d2")] {
            bind(c, S1, agent, id);
            moved(
                c,
                id,
                T0,
                "submit_design",
                &format!("swarm-designer@{agent}"),
            );
        }
        moved(
            c,
            approved,
            LATER + MIN,
            "approve_design",
            &format!("session:{S1}"),
        );
        claude_session::started(c, m, &proc_, "/w", "compact", LATER + 30 * MIN).unwrap();
    });
    let card = one(&db, hint(S1), Vec::new());
    assert_eq!(
        card.process_started_ms,
        Some(LATER),
        "the process's first start"
    );
    let earlier: Vec<(&str, bool)> = card
        .holds
        .iter()
        .map(|h| (h.uid.as_str(), h.earlier))
        .collect();
    assert_eq!(earlier, [("task:approved", false), ("task:leftover", true)]);
}

/// A task bound to the session with no time (so the binding itself touches nothing), whose only
/// dated record is a design submitted long before the current process started, after `touch` has
/// acted on it at `LATER + MIN`: whether it is earlier work, and its `touched_ms`.
fn earlier_after(
    touch: impl FnOnce(&Connection, &crate::WriteMeta, ItemId, i64) + Send + 'static,
) -> (bool, Option<i64>) {
    let db = db();
    let id = new_task(&db, "task:old", "Old");
    with(&db, move |c, m| {
        registry(c, S1, LATER);
        bind(c, S1, "d1", id);
        moved(c, id, T0, "submit_design", "swarm-designer@d1");
        touch(c, m, id, LATER + MIN);
    });
    let card = one(&db, hint(S1), Vec::new());
    let hold = card.holds.iter().find(|h| h.uid == "task:old").unwrap();
    (hold.earlier, hold.touched_ms)
}

/// The control for the per-source tests below: untouched since the process started, it is earlier.
#[test]
fn a_task_untouched_since_the_process_started_is_earlier() {
    let (earlier, touched) = earlier_after(|_, _, _, _| {});
    assert!(earlier);
    assert!(touched.is_some_and(|t| t < LATER), "{touched:?}");
}

#[test]
fn a_workflow_move_this_process_keeps_a_task_out_of_earlier() {
    let got = earlier_after(|c, _, id, at| {
        moved(c, id, at, "approve_design", &format!("session:{S1}"));
    });
    assert_eq!(got, (false, Some(LATER + MIN)));
}

#[test]
fn a_status_move_this_process_keeps_a_task_out_of_earlier() {
    let got = earlier_after(|c, _, id, at| {
        c.execute(
            &format!(
                "INSERT INTO task_transitions (txn_id, item_id, at, event, from_status, to_status,
                                               agent_id)
                 VALUES ('t', ?2, {ISO}, 'move', 'open', 'in_progress', 'someone')"
            ),
            params![at, id.get()],
        )
        .unwrap();
    });
    assert_eq!(got, (false, Some(LATER + MIN)));
}

#[test]
fn a_review_round_this_process_keeps_a_task_out_of_earlier() {
    let got = earlier_after(|c, _, id, at| {
        c.execute(
            &format!(
                "INSERT INTO reviews (item_id, kind, ns, sha, actor, txn_id, at)
                 VALUES (?2, 'recorded', 'codereviews/r1', 'abc', 'reviewer', NULL, {ISO})"
            ),
            params![at, id.get()],
        )
        .unwrap();
    });
    assert_eq!(got, (false, Some(LATER + MIN)));
}

#[test]
fn a_binding_this_process_keeps_a_task_out_of_earlier() {
    let got = earlier_after(|c, _, id, at| {
        c.execute(
            &format!(
                "INSERT INTO agent_bindings (session, agent_id, item_id, bound_at)
                 VALUES (?2, 'impl-1', ?3, {ISO})"
            ),
            params![at, S1, id.get()],
        )
        .unwrap();
    });
    assert_eq!(got, (false, Some(LATER + MIN)));
}

/// Another session's claim: the session does not claim it, so only the claim's time can keep it.
#[test]
fn a_claim_by_anyone_this_process_keeps_a_task_out_of_earlier() {
    let got = earlier_after(|c, _, id, at| claim(c, id, S2, at));
    assert_eq!(got, (false, Some(LATER + MIN)));
}

/// **A claim let go leaves its trace in the changelog alone.** A release NULLs `items.claimed_at`,
/// so a task claimed and released this process, with nothing else since, is still this process's.
/// Taken and released through `claim.rs` itself; only the entries' times are set, to the fixture's
/// clock: the claim's before the process started, the release's after.
#[test]
fn a_claim_released_this_process_keeps_a_task_out_of_earlier() {
    let got = earlier_after(|c, m, id, at| {
        let owner = format!("session:12@{S2}:/tmp/wt");
        assert!(crate::claim::claim(c, m, id, &owner).unwrap());
        assert!(crate::claim::release(c, m, id, &owner).unwrap());
        for (op, when) in [("claim", T0), ("release", at)] {
            let changed = c
                .execute(
                    &format!(
                        "UPDATE changelog SET ts = {ISO}
                         WHERE entity_type = 'items' AND entity_id = ?2 AND op = ?3"
                    ),
                    params![when, id.get().to_string(), op],
                )
                .unwrap();
            assert_eq!(changed, 1, "{op}");
        }
    });
    assert_eq!(got, (false, Some(LATER + MIN)));
}
