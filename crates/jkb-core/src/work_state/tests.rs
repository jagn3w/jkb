//! The three work states, each from the smallest fixture that shows it.

use rusqlite::{params, Connection};

use super::{all, HolderSession, PlanWork, WorkState};
use crate::design::{self, prompts, Author, Launch};
use crate::location::set_facet;
use crate::task::{create, NewTask, Under};
use crate::timeline::{LiveAgent, FACET_SWARM_LEAD};
use crate::Db;
use jkb_types::ItemId;

const T0: i64 = 1_800_000_000_000;
const S1: &str = "11111111-aaaa-4bbb-8ccc-000000000001";
const ISO: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', ?1 / 1000.0, 'unixepoch')";

fn db() -> Db {
    Db::open_in_memory().unwrap()
}

fn task(db: &Db, uid: &str) -> ItemId {
    let uid = uid.to_owned();
    db.write_txn("t", move |c, m| {
        create(c, m, &NewTask::new(uid.clone(), uid, Under::inbox_of("t")))
    })
    .unwrap()
}

fn with(db: &Db, f: impl FnOnce(&Connection, &crate::WriteMeta) + Send + 'static) {
    db.write_txn("t", move |c, m| {
        f(c, m);
        Ok(())
    })
    .unwrap();
}

fn claim(c: &Connection, id: ItemId, owner: &str, at: i64) {
    c.execute(
        &format!("UPDATE items SET claimant_id = ?2, claimed_at = {ISO} WHERE id = ?3"),
        params![at, owner, id.get()],
    )
    .unwrap();
}

fn registry(c: &Connection, session: &str, started: i64, ended: Option<i64>) {
    c.execute(
        "INSERT INTO claude_sessions (session, pid, instance, cwd, started_at, start_source, seen_at,
                                      process_started_at, ended_at, end_reason)
         VALUES (?1, '7', 'h', '/w', ?2, 'startup', ?2, ?2, ?3,
                 CASE WHEN ?3 IS NULL THEN NULL ELSE 'other' END)",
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

fn active(c: &Connection, session: &str, agent: &str, at: i64) {
    c.execute(
        "INSERT INTO claude_subagent_activity (session, agent_id, agent_type, started_at, last_active)
         VALUES (?1, ?2, 'implementer', ?3, ?3)",
        params![session, agent, at],
    )
    .unwrap();
}

fn state(db: &Db, id: ItemId, live: Vec<LiveAgent>) -> WorkState {
    db.read(move |c| all(c, &live))
        .unwrap()
        .remove(&id)
        .unwrap()
}

#[test]
fn an_untouched_task_is_waiting() {
    let db = db();
    let a = task(&db, "task:a");
    assert_eq!(state(&db, a, vec![]), WorkState::Waiting);
}

/// A coordinator's claim alone is never "being worked on", however live its session.
#[test]
fn a_claim_alone_is_claimed_with_its_idle_time() {
    let db = db();
    let a = task(&db, "task:a");
    with(&db, move |c, _| {
        registry(c, S1, T0, None);
        claim(c, a, &format!("claude-session:{S1}"), T0 + 5);
    });
    match state(&db, a, vec![]) {
        WorkState::Claimed {
            holder,
            idle_since_ms,
            holder_ended,
            sent,
        } => {
            assert_eq!(holder.session.as_deref(), Some(S1));
            assert_eq!(holder.session_state, HolderSession::Live);
            assert!(!holder_ended);
            assert_eq!(idle_since_ms, Some(T0 + 5), "the claim is its newest act");
            assert_eq!(sent, None);
        }
        other => panic!("{other:?}"),
    }
}

/// A claim whose session has ended reads as one nobody can be working on.
#[test]
fn a_claim_of_an_ended_session_can_be_taken_over() {
    let db = db();
    let a = task(&db, "task:a");
    with(&db, move |c, _| {
        registry(c, S1, T0, Some(T0 + 10));
        claim(c, a, &format!("claude-session:{S1}"), T0 + 5);
    });
    match state(&db, a, vec![]) {
        WorkState::Claimed {
            holder,
            holder_ended,
            ..
        } => {
            assert!(holder_ended);
            assert_eq!(holder.session_state, HolderSession::Ended);
        }
        other => panic!("{other:?}"),
    }
}

/// A running subagent bound to the task, or to its group's lead, is on it; one that has ended is not.
#[test]
fn a_running_subagent_bound_to_it_or_its_lead_is_on_it() {
    let db = db();
    let lead = task(&db, "task:lead");
    let member = task(&db, "task:member");
    with(&db, move |c, m| {
        registry(c, S1, T0, None);
        set_facet(c, m, member, FACET_SWARM_LEAD, "task:lead").unwrap();
        bind(c, S1, "agent-1", lead);
        active(c, S1, "agent-1", T0 + 1);
    });
    let live = vec![LiveAgent {
        session: S1.to_owned(),
        agent_id: Some("agent-1".to_owned()),
        agent_type: Some("implementer".to_owned()),
        minted_by: 1,
    }];
    for id in [lead, member] {
        match state(&db, id, live.clone()) {
            WorkState::Active { who } => {
                assert_eq!(who.len(), 1);
                assert_eq!(who[0].agent_id.as_deref(), Some("agent-1"));
                assert_eq!(who[0].since_ms, Some(T0 + 1));
                assert!(who[0].in_tool_call);
            }
            other => panic!("{other:?}"),
        }
    }
    with(&db, move |c, _| {
        c.execute(
            "INSERT INTO claude_subagent_ends (session, agent_id, ended_at) VALUES (?1, 'agent-1', ?2)",
            params![S1, T0 + 2],
        )
        .unwrap();
    });
    assert_eq!(state(&db, lead, vec![]), WorkState::Waiting);
}

/// The session holding the claim, launched for exactly this task, live and not waiting on the
/// operator, is on it; once it waits on the operator, the task reads claimed.
#[test]
fn a_session_launched_for_the_task_is_on_it_until_it_waits_on_the_operator() {
    let db = db();
    let a = db
        .write_txn("t", |c, m| {
            let d = design::create(c, m, "jkb", "Design", "Body.", &Author::operator())?;
            let p = crate::plan::create(c, m, &d.uid, "Plan", &["step".to_owned()])?;
            let id = create(
                c,
                m,
                &NewTask::new(
                    "task:a".to_owned(),
                    "A".to_owned(),
                    Under::Parent(crate::item::id_for_uid(c, &p.steps[0].uid)?.unwrap()),
                ),
            )?;
            prompts::record(
                c,
                m,
                &prompts::RecordPrompt {
                    design: d.uid,
                    session: S1.to_owned(),
                    cwd: "/w".to_owned(),
                    launch: Launch::Task,
                    subject: Some("task:a".to_owned()),
                    quote: None,
                    title: "Play: A".to_owned(),
                },
            )?;
            Ok(id)
        })
        .unwrap();
    with(&db, move |c, _| {
        registry(c, S1, T0, None);
        claim(c, a, &format!("claude-session:{S1}"), T0 + 5);
    });
    assert!(matches!(state(&db, a, vec![]), WorkState::Active { .. }));
    with(&db, move |c, _| {
        c.execute(
            "INSERT INTO notify_sessions (session, tool, owner, instance, updated_at)
             VALUES (?1, '', '', '', ?2)",
            params![S1, T0],
        )
        .unwrap();
    });
    assert!(matches!(state(&db, a, vec![]), WorkState::Claimed { .. }));
}

#[test]
fn a_plan_counts_its_tasks_by_state() {
    let db = db();
    let a = task(&db, "task:a");
    let b = task(&db, "task:b");
    with(&db, move |c, _| {
        registry(c, S1, T0, None);
        claim(c, a, &format!("claude-session:{S1}"), T0);
    });
    let states = db.read(|c| all(c, &[])).unwrap();
    let w = PlanWork::of([a, b].iter(), &states);
    assert_eq!((w.active, w.claimed, w.waiting), (0, 1, 1));
}

// ---- The live sessions launched on a plan or a task -----------------------------------------------

const S2: &str = "11111111-aaaa-4bbb-8ccc-000000000002";
const S3: &str = "11111111-aaaa-4bbb-8ccc-000000000003";

/// A design with one plan of one step: `(design uid, plan uid, step uid)`.
pub(crate) fn a_plan(db: &Db, title: &str) -> (String, String, String) {
    let title = title.to_owned();
    db.write_txn("t", move |c, m| {
        let d = design::create(c, m, "jkb", &title, "Body.", &Author::operator())?.uid;
        let p = crate::plan::create(c, m, &d, &title, &["step".to_owned()])?;
        Ok((d, p.uid, p.steps[0].uid.clone()))
    })
    .unwrap()
}

/// `session`'s launch on `subject` (a plan's *Play* for `Launch::Play`, a task's for
/// `Launch::Task`), recorded as the app records it, with its registry row: live, ended, or none.
pub(crate) fn launched(
    db: &Db,
    design: &str,
    session: &str,
    launch: Launch,
    subject: &str,
    registry_row: Option<bool>,
) {
    let (design, session, subject) = (design.to_owned(), session.to_owned(), subject.to_owned());
    db.write_txn("t", move |c, m| {
        prompts::record(
            c,
            m,
            &prompts::RecordPrompt {
                design,
                session: session.clone(),
                cwd: "/w".to_owned(),
                launch,
                subject: Some(subject),
                quote: None,
                title: "Play: it".to_owned(),
            },
        )?;
        if let Some(live) = registry_row {
            registry(c, &session, T0, (!live).then_some(T0 + 10));
        }
        Ok(())
    })
    .unwrap();
}

fn live_on(db: &Db) -> std::collections::HashMap<String, Vec<super::Worker>> {
    db.read(|c| super::launched_live(c, &[])).unwrap()
}

/// A live session is listed under the plan or task it was launched on; an ended one is not, nor one
/// with no registry row yet (a launch whose Claude never started must not hold its plan forever).
#[test]
fn a_live_launch_is_listed_under_its_subject_and_an_ended_or_unstarted_one_is_not() {
    let db = db();
    let (d, plan, step) = a_plan(&db, "Ship");
    task_under(&db, "task:a", &step);
    launched(&db, &d, S1, Launch::Play, &plan, Some(true));
    launched(&db, &d, S2, Launch::Task, "task:a", Some(true));
    let live = live_on(&db);
    assert_eq!(live[&plan].len(), 1);
    assert_eq!(live[&plan][0].session, S1);
    assert_eq!(live[&plan][0].session_name, "Play: it");
    assert!(live[&plan][0].since_ms.is_some(), "since its launch");
    assert_eq!(live["task:a"][0].session, S2);

    let db2 = self::db();
    let (d, plan, _) = a_plan(&db2, "Ship");
    launched(&db2, &d, S1, Launch::Play, &plan, Some(false));
    launched(&db2, &d, S3, Launch::Play, &plan, None);
    assert!(live_on(&db2).is_empty(), "{:?}", live_on(&db2));
}

/// A session waiting on the operator is still on its plan, unlike the Active rule for one task.
#[test]
fn a_launched_session_waiting_on_the_operator_is_still_listed() {
    let db = db();
    let (d, plan, _) = a_plan(&db, "Ship");
    launched(&db, &d, S1, Launch::Play, &plan, Some(true));
    with(&db, move |c, _| {
        c.execute(
            "INSERT INTO notify_sessions (session, tool, owner, instance, updated_at)
             VALUES (?1, '', '', '', ?2)",
            params![S1, T0],
        )
        .unwrap();
    });
    assert_eq!(live_on(&db)[&plan][0].session, S1);
}

/// A task under `step`.
fn task_under(db: &Db, uid: &str, step: &str) -> ItemId {
    let (uid, step) = (uid.to_owned(), step.to_owned());
    db.write_txn("t", move |c, m| {
        let step = crate::item::id_for_uid(c, &step)?.unwrap();
        create(c, m, &NewTask::new(uid.clone(), uid, Under::Parent(step)))
    })
    .unwrap()
}

/// A launch alone never marks a plan's tasks as being worked on, and `PlanWork::of` stays a count.
#[test]
fn a_launch_alone_leaves_the_plan_s_tasks_waiting() {
    let db = db();
    let (d, plan, step) = a_plan(&db, "Ship");
    let a = task_under(&db, "task:a", &step);
    launched(&db, &d, S1, Launch::Play, &plan, Some(true));
    assert_eq!(state(&db, a, vec![]), WorkState::Waiting);
    let states = db.read(|c| all(c, &[])).unwrap();
    let w = PlanWork::of([a].iter(), &states);
    assert_eq!((w.active, w.claimed, w.waiting), (0, 0, 1));
    assert!(w.sessions.is_empty(), "the caller fills it");
    assert_eq!(
        db.read(move |c| super::plan_of(c, a)).unwrap().as_deref(),
        Some(plan.as_str())
    );
}

/// The read runs the same statements for 1 plan and for 50.
#[test]
fn launched_live_runs_the_same_statements_at_any_size() {
    use std::sync::{Arc, Mutex};

    use rusqlite::trace::{TraceEvent, TraceEventCodes};

    let mut counts = Vec::new();
    for n in [1_usize, 50] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jkb.db");
        let db = Db::open(&path).unwrap();
        for i in 0..n {
            let (d, plan, _) = a_plan(&db, &format!("Plan {i}"));
            let session = format!("11111111-aaaa-4bbb-8ccc-{i:012}");
            launched(&db, &d, &session, Launch::Play, &plan, Some(true));
        }
        drop(db);
        let mut conn = crate::db::open(&path, &crate::in_tree_registry().unwrap()).unwrap();
        let seen = Arc::new(Mutex::new(0_usize));
        let sink = Arc::clone(&seen);
        conn.trace_v2(
            TraceEventCodes::SQLITE_TRACE_STMT,
            Some(move |e: TraceEvent<'_>| {
                if let TraceEvent::Stmt(..) = e {
                    *sink.lock().unwrap() += 1;
                }
            }),
        )
        .unwrap();
        let live = super::launched_live(&conn, &[]).unwrap();
        conn.trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>)
            .unwrap();
        assert_eq!(live.len(), n);
        counts.push(*seen.lock().unwrap());
    }
    assert_eq!(
        counts[0], counts[1],
        "the statement count grew with the plans"
    );
}

#[test]
fn the_claims_read_uses_its_index() {
    let plan = db()
        .read(|c| {
            let rows: Vec<String> = c
                .prepare(&format!("EXPLAIN QUERY PLAN {}", super::claims_sql()))?
                .query_map([], |r| r.get::<_, String>(3))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .unwrap();
    assert!(
        plan.iter()
            .any(|d| d.contains("USING INDEX idx_items_claimed")),
        "the claims read scans every item: {plan:#?}"
    );
}

// ---- The work states of a few tasks ---------------------------------------------------------------

/// A design whose one approved span is staged into its plan's one step and then changed: the step
/// reads changed since staged — the span analysis a full graph read runs, and a containment read
/// skips. `(design uid, plan uid, step uid)`.
pub(crate) fn a_plan_with_a_pending_change(db: &Db, title: &str) -> (String, String, String) {
    let title = title.to_owned();
    db.write_txn("t", move |c, m| {
        let op = Author::operator();
        let body = "Build the thing carefully.";
        let d = design::create(c, m, "jkb", &title, body, &op)?.uid;
        let token = |c: &crate::Conn<'_>| design::read(c, &d).map(|t| t.version.token());
        let span = design::add_span(
            c,
            m,
            &d,
            &token(c)?,
            body,
            None,
            design::Reviewer::Operator,
            &op,
        )?
        .span
        .unwrap();
        design::approve(c, m, &span, &token(c)?, &design::Approver::Operator)?;
        let p = crate::plan::create(c, m, &d, &title, &["step".to_owned()])?;
        let step = p.steps[0].uid.clone();
        crate::plan::stage(c, m, &span, &step)?;
        let change = design::Edit::InsertAfter {
            find: "thing ".to_owned(),
            occurrence: None,
            text: "very ".to_owned(),
        };
        design::edit(c, m, &d, &token(c)?, &change, &op)?;
        Ok((d, p.uid, step))
    })
    .unwrap()
}

/// One task of a random fixture: what it is and who has it.
#[derive(Debug, Clone)]
struct Drawn {
    /// 0 open, 1 in progress, 2 done.
    status: u8,
    /// 0 in the inbox, 1 under the plan's step, 2 under the task before it (a subtask, under the step
    /// when it is the first), 3 under a chunk of a document.
    under: u8,
    /// Claimed by session 0, 1 or 2 (by its main agent), 3 by the subagent bound to the next task,
    /// or nobody.
    claimed_by: Option<usize>,
    /// Bound to session 0's, 1's or 2's subagent, which is running or has ended.
    bound: Option<(usize, bool)>,
    /// Its `swarm-lead=` names this task (an index into the fixture's tasks), or (8) the chunk: a
    /// uid that is not a task's.
    lead: Option<usize>,
    /// Sent to session 0, 1 or 2, not yet taken.
    sent_to: Option<usize>,
    /// Asked about by `for_tasks`.
    asked: bool,
}

fn drawn() -> impl proptest::strategy::Strategy<Value = Drawn> {
    use proptest::prelude::*;
    (
        0..3_u8,
        0..4_u8,
        proptest::option::of(0..4_usize),
        proptest::option::of((0..3_usize, any::<bool>())),
        proptest::option::of(0..9_usize),
        proptest::option::of(0..3_usize),
        any::<bool>(),
    )
        .prop_map(
            |(status, under, claimed_by, bound, lead, sent_to, asked)| Drawn {
                status,
                under,
                claimed_by,
                bound,
                lead,
                sent_to,
                asked,
            },
        )
}

/// The three sessions of a random fixture: session 0 is live and launched on the plan (and waits on
/// the operator when `awaiting`), session 1 has ended, and session 2 has whatever process rows the
/// fixture draws (none: unknown).
const SESSIONS: [&str; 3] = [S1, S2, S3];

/// The history of a random fixture besides its tasks' own: extra process rows (a session, ended,
/// pid-less), and other sessions' subagents bound to a task (an index), running or killed with no
/// end recorded, or ended.
#[derive(Debug, Clone)]
struct History {
    rows: Vec<(usize, bool, bool)>,
    others: Vec<(usize, u8)>,
}

fn history() -> impl proptest::strategy::Strategy<Value = History> {
    use proptest::prelude::*;
    (
        proptest::collection::vec((0..3_usize, any::<bool>(), any::<bool>()), 0..6),
        proptest::collection::vec((0..8_usize, 0..3_u8), 0..5),
    )
        .prop_map(|(rows, others)| History { rows, others })
}

/// The subagent ends table.
const ENDS: &str = "claude_subagent_ends"; // harness-leak: the table the history writes

/// A document with one chunk, for tasks contained under a chunk: the chunk's id.
fn a_chunk(c: &Connection, m: &crate::WriteMeta) -> crate::Result<ItemId> {
    let new = |uid: &str, kind: &str| crate::item::NewItem {
        uid: uid.to_owned(),
        kind: kind.to_owned(),
        content: Some(format!("{kind} text")),
        content_hash: None,
        mime: None,
    };
    let doc = crate::item::upsert(c, m, &new("document:d", "document"))?;
    let chunk = crate::item::upsert(c, m, &new("chunk:c", crate::item::CHUNK_KIND))?;
    crate::containment::contain(c, m, chunk, doc, 0)?;
    Ok(chunk)
}

/// What each drawn task has: its status, claim, binding, lead and send.
fn give(
    c: &Connection,
    m: &crate::WriteMeta,
    tasks: &[Drawn],
    ids: &[ItemId],
) -> crate::Result<()> {
    let n = tasks.len();
    for (i, t) in tasks.iter().enumerate() {
        let id = ids[i];
        let status = match t.status {
            1 => Some(jkb_types::TaskStatus::InProgress),
            2 => Some(jkb_types::TaskStatus::Done),
            _ => None,
        };
        if let Some(s) = status {
            crate::task::set_status(c, m, id, s)?;
        }
        match t.claimed_by {
            Some(3) => claim(c, id, &format!("agent:agent-{}", (i + 1) % n), T0 + 1),
            Some(s) => claim(c, id, &format!("claude-session:{}", SESSIONS[s]), T0 + 1),
            None => {}
        }
        if let Some((s, running)) = t.bound {
            // A binding names one task, so each bound task has its own subagent.
            let agent = format!("agent-{i}");
            bind(c, SESSIONS[s], &agent, id);
            c.execute(
                "INSERT OR IGNORE INTO claude_subagent_activity
                     (session, agent_id, agent_type, started_at, last_active)
                 VALUES (?1, ?2, 'implementer', ?3, ?3)",
                params![SESSIONS[s], agent, T0 + 2],
            )?;
            if !running {
                c.execute(
                    "INSERT OR IGNORE INTO claude_subagent_ends (session, agent_id, ended_at)
                     VALUES (?1, ?2, ?3)",
                    params![SESSIONS[s], agent, T0 + 3],
                )?;
            }
        }
        match t.lead {
            Some(8) => set_facet(c, m, id, FACET_SWARM_LEAD, "chunk:c")?,
            Some(l) => set_facet(c, m, id, FACET_SWARM_LEAD, &format!("task:t{}", l % n))?,
            None => {}
        }
        if let Some(s) = t.sent_to {
            c.execute(
                "INSERT INTO task_assignments
                     (task_id, session, state, assigned_at, assigned_by)
                 VALUES (?1, ?2, 'sent', ?3, 'operator')",
                params![id.get(), SESSIONS[s], T0 + 4],
            )?;
        }
    }
    Ok(())
}

/// Build the random fixture: the tasks drawn, under a design whose plan's step reads changed since
/// staged, with session 0 launched on the plan, and the history drawn. Its tasks' ids, in order.
fn build(db: &Db, tasks: &[Drawn], hist: &History, awaiting: bool) -> (Vec<ItemId>, String) {
    let (d, plan, step) = a_plan_with_a_pending_change(db, "Ship");
    launched(db, &d, S1, Launch::Play, &plan, Some(true));
    let n = tasks.len();
    let (tasks, hist, step2) = (tasks.to_vec(), hist.clone(), step.clone());
    let ids = db
        .write_txn("t", move |c, m| {
            registry(c, S2, T0, Some(T0 + 10));
            for (k, (s, ended, blind)) in hist.rows.iter().enumerate() {
                c.execute(
                    &format!(
                        "INSERT INTO {REGISTRY} (session, pid, instance, cwd, started_at,
                                                 start_source, seen_at, ended_at, end_reason)
                         VALUES (?1, ?2, ?3, '/w', ?4, 'startup', ?4, ?5,
                                 CASE WHEN ?5 IS NULL THEN NULL ELSE 'other' END)"
                    ),
                    params![
                        SESSIONS[*s],
                        if *blind {
                            String::new()
                        } else {
                            format!("9{k}")
                        },
                        format!("x{k}"),
                        T0,
                        ended.then_some(T0 + 1),
                    ],
                )?;
            }
            if awaiting {
                c.execute(
                    "INSERT INTO notify_sessions (session, tool, owner, instance, updated_at)
                     VALUES (?1, '', '', '', ?2)",
                    params![S1, T0],
                )?;
            }
            let step_id = crate::item::id_for_uid(c, &step2)?.unwrap();
            let chunk = a_chunk(c, m)?;
            let mut ids: Vec<ItemId> = Vec::new();
            // The newest task in the sprint: a subtask goes under it (a task may hold subtasks
            // only inside a sprint), else under the step.
            let mut planned: Option<ItemId> = None;
            for (i, t) in tasks.iter().enumerate() {
                let uid = format!("task:t{i}");
                let under = match (t.under, planned) {
                    (1, _) | (2, None) => Under::Parent(step_id),
                    (2, Some(prev)) => Under::Parent(prev),
                    _ => Under::inbox_of("t"),
                };
                let id = create(c, m, &NewTask::new(uid.clone(), uid, under))?;
                if t.under == 3 {
                    crate::containment::contain(c, m, id, chunk, 0)?;
                }
                if matches!(t.under, 1 | 2) {
                    planned = Some(id);
                }
                ids.push(id);
            }
            give(c, m, &tasks, &ids)?;
            // Other sessions' subagents: what a read of every binding walks.
            for (k, (task, end)) in hist.others.iter().enumerate() {
                let session = format!("22222222-aaaa-4bbb-8ccc-{k:012}");
                let agent = format!("other-{k}");
                registry(c, &session, T0, Some(T0 + 1));
                bind(c, &session, &agent, ids[task % n]);
                active(c, &session, &agent, T0 + 5);
                if *end == 2 {
                    c.execute(
                        &format!(
                            "INSERT INTO {ENDS} (session, agent_id, ended_at) VALUES (?1, ?2, ?3)"
                        ),
                        params![session, agent, T0 + 6],
                    )?;
                }
            }
            Ok(ids)
        })
        .unwrap();
    (ids, step)
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(32))]

    /// `for_tasks(ids)` is `all()` restricted to `ids`, the whole `WorkState` value included, over
    /// random claims (by a session or by a subagent bound to another task), bindings, running,
    /// killed and ended subagents, groups (with leads in and out of the held set, and a lead naming
    /// a chunk), sends (to a live, an ended and an unknown session), tasks under the plan's step,
    /// under another task and under a chunk, process rows live, ended and pid-less, other sessions'
    /// bindings, and a launch on a plan whose step reads changed since staged: the evidence of the
    /// held tasks alone and a graph of their ancestors alone leave out only what no held task's
    /// state reads.
    #[test]
    fn work_states_for_held_tasks_match_the_whole_derivation(
        tasks in proptest::collection::vec(drawn(), 1..8),
        hist in history(),
        awaiting in proptest::prelude::any::<bool>(),
    ) {
        let db = db();
        let (ids, step) = build(&db, &tasks, &hist, awaiting);
        let asked: std::collections::BTreeSet<ItemId> = tasks
            .iter()
            .zip(&ids)
            .filter(|(t, _)| t.asked)
            .map(|(_, id)| *id)
            .collect();
        let live = vec![LiveAgent {
            session: S1.to_owned(),
            agent_id: Some("agent-0".to_owned()),
            agent_type: Some("implementer".to_owned()),
            minted_by: 1,
        }];
        let (whole, some, differ) = {
            let asked = asked.clone();
            db.read(move |c| {
                let full = crate::plan::snapshot::Snapshot::read(c)?;
                let step = crate::item::id_for_uid(c, &step)?.unwrap().get();
                // The fixture holds what the whole graph reads and the held tasks' ancestors do
                // not (a step's change mark and its content), or the test proves nothing.
                let differ = full.changed_since_staged(step) && !full.name(step).1.is_empty();
                Ok((all(c, &live)?, super::for_tasks(c, &asked, &live)?, differ))
            })
            .unwrap()
        };
        proptest::prop_assert!(differ, "the fixture's step reads no change");
        let expected: std::collections::HashMap<ItemId, WorkState> = whole
            .into_iter()
            .filter(|(id, _)| asked.contains(id))
            .collect();
        proptest::prop_assert_eq!(some, expected);
    }
}

/// The identity on the shapes the bounded reads could get wrong, each present at once: a held
/// task under a step under a plan, held by the session launched on the plan; a held subtask under
/// a held task; a held task contained under a chunk; a held task whose lead is outside the held set
/// and has a running subagent bound to it; a lead uid naming a chunk; a send to an ended session; a
/// claim held by a subagent whose binding is to another task; and every other session's history (an
/// ended process row, a killed subagent bound to a finished task).
#[test]
fn work_states_for_held_tasks_match_on_every_listed_shape() {
    let drawn = |under, claimed_by, bound, lead, sent_to, asked| Drawn {
        status: 0,
        under,
        claimed_by,
        bound,
        lead,
        sent_to,
        asked,
    };
    let tasks = [
        // 0: under the step, held by session 0 (launched on the plan).
        drawn(1, Some(0), None, None, None, true),
        // 1: a subtask of 0, held too.
        drawn(2, None, None, None, None, true),
        // 2: under the chunk, its lead (3) not held.
        drawn(3, None, None, Some(3), None, true),
        // 3: the lead, with a running subagent of session 0 bound to it.
        drawn(0, None, Some((0, true)), None, None, false),
        // 4: its lead uid names the chunk; sent to the ended session.
        drawn(0, None, None, Some(8), Some(1), true),
        // 5: claimed by the subagent bound to the next task, 6.
        drawn(0, Some(3), None, None, None, true),
        // 6: bound to session 2's running subagent, not held.
        drawn(0, None, Some((2, true)), None, None, false),
    ];
    let hist = History {
        rows: vec![(2, false, false), (0, true, true)],
        others: vec![(6, 1), (3, 2), (1, 0)],
    };
    let db = db();
    let (ids, _) = build(&db, &tasks, &hist, false);
    let asked: std::collections::BTreeSet<ItemId> = tasks
        .iter()
        .zip(&ids)
        .filter(|(t, _)| t.asked)
        .map(|(_, id)| *id)
        .collect();
    let (whole, some) = {
        let asked = asked.clone();
        db.read(move |c| Ok((all(c, &[])?, super::for_tasks(c, &asked, &[])?)))
            .unwrap()
    };
    let expected: std::collections::HashMap<ItemId, WorkState> = whole
        .into_iter()
        .filter(|(id, _)| asked.contains(id))
        .collect();
    assert_eq!(some, expected);
    // The fixture shows the shapes, or it proves nothing.
    assert!(
        matches!(&some[&ids[0]], WorkState::Active { .. }),
        "task 0 (held by the session launched on its plan): {:?}",
        some[&ids[0]]
    );
    assert!(
        matches!(&some[&ids[2]], WorkState::Active { who } if who[0].agent_id.as_deref() == Some("agent-3")),
        "task 2 (its lead's subagent is on it): {:?}",
        some[&ids[2]]
    );
    assert_eq!(
        some[&ids[4]],
        WorkState::Waiting,
        "sent to an ended session"
    );
    assert!(
        matches!(&some[&ids[5]], WorkState::Claimed { holder, .. } if holder.session.as_deref() == Some(S3)),
        "task 5 (claimed by session 2's subagent bound to task 6): {:?}",
        some[&ids[5]]
    );
}

// ---- The bounded reads --------------------------------------------------------------------------

/// The query plan's detail lines of `sql`, its parameters bound NULL.
fn plan_lines(c: &Connection, sql: &str) -> Vec<String> {
    let mut stmt = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
    let nulls = std::iter::repeat_n(rusqlite::types::Null, stmt.parameter_count());
    stmt.query_map(rusqlite::params_from_iter(nulls), |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

use crate::claude_session::SessionState; // harness-leak: the derivation's own session states

/// The session registry's table.
const REGISTRY: &str = "claude_sessions"; // harness-leak: the table the reads below are about

/// The whole-registry group-by the session facts read before, kept as the reference.
fn old_session_states_sql() -> String {
    format!(
        "SELECT session, count(*) FILTER (WHERE ended_at IS NULL),
                count(*) FILTER (WHERE pid = '')
           FROM {REGISTRY} GROUP BY session"
    )
}

fn old_session_states(c: &Connection) -> std::collections::HashMap<String, SessionState> {
    c.prepare(&old_session_states_sql())
        .unwrap()
        .query_map([], |r| {
            let (live, blind): (i64, i64) = (r.get(1)?, r.get(2)?);
            let state = match (live, blind) {
                (0, 0) => SessionState::Ended,
                (0, _) => SessionState::Unknown,
                _ => SessionState::Live,
            };
            Ok((r.get::<_, String>(0)?, state))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(48))]

    /// For random registries of live, ended and pid-less rows over many sessions, the read of the
    /// asked sessions gives each the state the whole registry's group-by gave it.
    #[test]
    fn session_facts_for_the_asked_sessions_match_the_whole_registry(
        rows in proptest::collection::vec(
            (0..12_usize, proptest::prelude::any::<bool>(), proptest::prelude::any::<bool>()),
            0..40,
        ),
        asked in proptest::collection::btree_set(0..14_usize, 0..14),
    ) {
        let session = |i: usize| format!("11111111-aaaa-4bbb-8ccc-{i:012}");
        let db = db();
        with(&db, move |c, _| {
            for (n, (s, ended, blind)) in rows.iter().enumerate() {
                c.execute(
                    &format!(
                        "INSERT INTO {REGISTRY} (session, pid, instance, cwd, started_at,
                                                 start_source, seen_at, ended_at, end_reason)
                         VALUES (?1, ?2, ?3, '/w', ?4, 'startup', ?4, ?5,
                                 CASE WHEN ?5 IS NULL THEN NULL ELSE 'other' END)"
                    ),
                    params![
                        session(*s),
                        if *blind { String::new() } else { format!("{n}") },
                        format!("i{n}"),
                        T0,
                        ended.then_some(T0 + 1),
                    ],
                )
                .unwrap();
            }
        });
        let asked: std::collections::BTreeSet<String> = asked.into_iter().map(session).collect();
        let (got, want) = db
            .read(move |c| {
                let facts = super::SessionFacts::read(c, &asked)?;
                let whole = old_session_states(c);
                let got: Vec<_> = asked.iter().map(|s| (s.clone(), facts.state(s))).collect();
                let want: Vec<_> = asked
                    .iter()
                    .map(|s| {
                        (
                            s.clone(),
                            whole
                                .get(s)
                                .copied()
                                .unwrap_or(SessionState::Unknown),
                        )
                    })
                    .collect();
                Ok((got, want))
            })
            .unwrap();
        proptest::prop_assert_eq!(got, want);
    }
}

/// The session facts search the registry per asked session from an index holding every column
/// they count (the sessions extension's V1), never group it whole nor read a row.
#[test]
fn the_session_states_read_searches_the_registry_key() {
    let plan = db()
        .read(|c| Ok(plan_lines(c, super::SESSION_STATES_SQL)))
        .unwrap();
    let search = format!("SEARCH {REGISTRY} USING COVERING INDEX idx_{REGISTRY}_state (session=?)");
    assert!(
        plan.iter().any(|l| l.starts_with(&search)),
        "the session states read: {plan:#?}"
    );
    assert!(
        !plan
            .iter()
            .any(|l| l.starts_with(&format!("SCAN {REGISTRY}"))),
        "the session states read scans the registry: {plan:#?}"
    );
}

/// A lookup of a session the facts were not asked about fails a test build at once.
#[test]
#[should_panic(expected = "was looked up but not read")]
fn a_lookup_outside_the_asked_sessions_fails_a_test_build() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jkb.db");
    drop(Db::open(&path).unwrap());
    let conn = crate::db::open(&path, &crate::in_tree_registry().unwrap()).unwrap();
    let facts = super::SessionFacts::read(&conn, &std::collections::BTreeSet::new()).unwrap();
    let _ = facts.state(S1);
}

/// **The plan pins** of the two run-request reads: each searches its partial index (V066), never
/// the ledger of every request filed.
#[test]
fn the_run_reads_search_exec_requests() {
    let (running, idle) = db()
        .read(|c| {
            Ok((
                plan_lines(c, super::RUNNING_RUNS_SQL),
                plan_lines(c, super::IDLE_RUNS_SQL),
            ))
        })
        .unwrap();
    assert_eq!(
        running,
        ["SEARCH exec_requests USING INDEX idx_exec_requests_running_task (task_id>?)"],
        "the running runs read"
    );
    assert!(
        idle.iter().any(|l| l.starts_with(
            "SEARCH exec_requests USING COVERING INDEX idx_exec_requests_task (task_id=?)"
        )),
        "the idle runs read: {idle:#?}"
    );
    assert!(
        !idle.iter().any(|l| l.starts_with("SCAN exec_requests")),
        "the idle runs read scans the ledger: {idle:#?}"
    );
}

/// **The plan pins** of the reads keyed by the asked sessions and the held tasks: each a search,
/// none a scan of a table that keeps a row per session, subagent or binding ever seen.
#[test]
fn the_scoped_reads_search_their_keys() {
    let db = db();
    let lines = db
        .read(|c| {
            Ok([
                ("names", plan_lines(c, super::SESSION_NAMES_SQL)),
                ("launches", plan_lines(c, &super::launched_sql())),
                ("leads", plan_lines(c, super::SCOPED_LEADS_SQL)),
                ("lead tasks", plan_lines(c, super::LEAD_TASKS_SQL)),
                ("bound", plan_lines(c, super::SCOPED_BOUND_SQL)),
                (
                    "running",
                    plan_lines(
                        c,
                        &super::Scope::Tasks(&std::collections::BTreeSet::new()).running_sql(),
                    ),
                ),
            ])
        })
        .unwrap();
    let want = [
        (
            "names",
            format!("SEARCH {NAMES} USING INDEX sqlite_autoindex_{NAMES}_1 (session=?)"),
        ),
        (
            "launches",
            "SEARCH items USING INDEX sqlite_autoindex_items_1 (uid=?)".to_owned(),
        ),
        (
            "leads",
            "SEARCH tag_applications USING COVERING INDEX sqlite_autoindex_tag_applications_1"
                .to_owned(),
        ),
        (
            "lead tasks",
            "SEARCH items USING INDEX sqlite_autoindex_items_1 (uid=?)".to_owned(),
        ),
        (
            "bound",
            "SEARCH agent_bindings USING INDEX idx_agent_bindings_point".to_owned(),
        ),
        (
            "running",
            "SEARCH a USING PRIMARY KEY (session=? AND agent_id=?)".to_owned(),
        ),
    ];
    for ((name, plan), (_, want)) in lines.iter().zip(&want) {
        assert!(
            plan.iter().any(|l| l.starts_with(want.as_str())),
            "the {name} read: {plan:#?}"
        );
        assert!(
            !plan.iter().any(|l| l.starts_with("SCAN")
                && !l.starts_with("SCAN json_each")
                && !l.contains("CORRELATED")),
            "the {name} read scans: {plan:#?}"
        );
        assert!(
            !plan.iter().any(|l| l.contains("idx_items_kind_status")),
            "the {name} read ranges the kind index: {plan:#?}"
        );
    }
}

/// The session names table.
const NAMES: &str = "claude_session_names"; // harness-leak: the table the names read is pinned to

/// What one session of a random registry has: its process rows (ended, pid-less), a name, and a
/// launch (0 a plan's *Play*, 1 a task's, 2 a *Discuss*, 3 none).
#[derive(Debug, Clone)]
struct Seat {
    rows: Vec<(bool, bool)>,
    named: bool,
    launch: u8,
}

fn seat() -> impl proptest::strategy::Strategy<Value = Seat> {
    use proptest::prelude::*;
    (
        proptest::collection::vec((any::<bool>(), any::<bool>()), 0..3),
        any::<bool>(),
        0..4_u8,
    )
        .prop_map(|(rows, named, launch)| Seat {
            rows,
            named,
            launch,
        })
}

/// A launch record as the reference reads it: its session, launch, subject, title and time.
type LaunchRow = (
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    Option<i64>,
);

/// [`super::launched_live`] as it read before: every launch record, every session's state grouped
/// over the whole registry, every name, then filtered to the live sessions.
fn old_launched_live(c: &Connection) -> std::collections::HashMap<String, Vec<super::Worker>> {
    let states = old_session_states(c);
    let names: std::collections::HashMap<String, String> = c
        .prepare(&format!(
            "SELECT session, coalesce(operator_name, first_message) FROM {NAMES}"
        ))
        .unwrap()
        .query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .unwrap()
        .filter_map(|r| {
            let (s, n) = r.unwrap();
            n.map(|n| (s, n))
        })
        .collect();
    let rows: Vec<LaunchRow> = c
        .prepare(&format!(
            "SELECT json_extract(metadata, '$.session'), json_extract(metadata, '$.launch'),
                    json_extract(metadata, '$.subject'), COALESCE(content, ''), {at}
               FROM items WHERE kind = ?1 AND json_valid(metadata)",
            at = crate::timeline::ms("created_at")
        ))
        .unwrap()
        .query_map([prompts::PROMPT_KIND], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let mut out: std::collections::HashMap<String, Vec<super::Worker>> =
        std::collections::HashMap::new();
    for (session, launch, subject, title, at_ms) in rows {
        let (Some(session), Some(launch), Some(subject)) = (session, launch, subject) else {
            continue;
        };
        if launch != Launch::Play.as_str() && launch != Launch::Task.as_str() {
            continue;
        }
        if states.get(&session) != Some(&SessionState::Live) {
            continue;
        }
        let name = names
            .get(&session)
            .cloned()
            .or_else(|| Some(title.clone()).filter(|t| !t.is_empty()))
            .unwrap_or_else(|| format!("session {}", session.chars().take(8).collect::<String>()));
        out.entry(subject).or_default().push(super::Worker {
            session: session.clone(),
            session_name: name.chars().take(super::MAX_NAME_CHARS).collect(),
            agent_id: None,
            role: None,
            agent_type: None,
            since_ms: at_ms,
            in_tool_call: false,
        });
    }
    for v in out.values_mut() {
        v.sort_by(|a, b| {
            a.since_ms
                .cmp(&b.since_ms)
                .then_with(|| a.session.cmp(&b.session))
        });
    }
    out
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(32))]

    /// Over random registries (live, ended and pid-less rows, and sessions with none), names, and
    /// launches of every kind (a plan's *Play*, a task's, a *Discuss*, none), reading the live
    /// sessions first gives what reading every launch and every session's state gave. It also pins
    /// that a launch record's uid is `prompt:<its session>`, which the keyed read relies on.
    #[test]
    fn launched_live_matches_the_whole_registry_read(
        seats in proptest::collection::vec(seat(), 0..8),
    ) {
        let db = db();
        let (d, plan, step) = a_plan(&db, "Ship");
        task_under(&db, "task:a", &step);
        let session = |i: usize| format!("11111111-aaaa-4bbb-8ccc-{i:012}");
        {
            let seats = seats.clone();
            db.write_txn("t", move |c, m| {
                for (i, seat) in seats.iter().enumerate() {
                    let s = session(i);
                    for (k, (ended, blind)) in seat.rows.iter().enumerate() {
                        c.execute(
                            &format!(
                                "INSERT INTO {REGISTRY} (session, pid, instance, cwd, started_at,
                                                         start_source, seen_at, ended_at, end_reason)
                                 VALUES (?1, ?2, ?3, '/w', ?4, 'startup', ?4, ?5,
                                         CASE WHEN ?5 IS NULL THEN NULL ELSE 'other' END)"
                            ),
                            params![
                                s,
                                if *blind { String::new() } else { format!("{k}") },
                                format!("i{k}"),
                                T0,
                                ended.then_some(T0 + 1),
                            ],
                        )?;
                    }
                    if seat.named {
                        c.execute(
                            &format!(
                                "INSERT INTO {NAMES} (session, operator_name, updated_at)
                                 VALUES (?1, ?2, ?3)"
                            ),
                            params![s, format!("Named {i}"), T0],
                        )?;
                    }
                    let (launch, subject, quote) = match seat.launch {
                        0 => (Launch::Play, Some(plan.clone()), None),
                        1 => (Launch::Task, Some("task:a".to_owned()), None),
                        2 => (Launch::Discuss, None, Some("Body.".to_owned())),
                        _ => continue,
                    };
                    prompts::record(
                        c,
                        m,
                        &prompts::RecordPrompt {
                            design: d.clone(),
                            session: s.clone(),
                            cwd: "/w".to_owned(),
                            launch,
                            subject,
                            quote,
                            title: format!("Play: {i}"),
                        },
                    )?;
                }
                Ok(())
            })
            .unwrap();
        }
        let (got, want, uids) = db
            .read(|c| {
                let uids: Vec<(String, Option<String>)> = c
                    .prepare(
                        "SELECT uid, json_extract(metadata, '$.session') FROM items WHERE kind = ?1",
                    )?
                    .query_map([prompts::PROMPT_KIND], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok((super::launched_live(c, &[])?, old_launched_live(c), uids))
            })
            .unwrap();
        for (uid, s) in &uids {
            proptest::prop_assert_eq!(Some(uid.clone()), s.as_deref().map(prompts::uid_for));
        }
        proptest::prop_assert_eq!(got, want);
    }
}
