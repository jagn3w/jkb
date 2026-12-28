//! What a summary costs: the statements it runs scale with the sessions and holds it names, never
//! with the database's history; the batched hold facts agree with the per-task reads they replaced;
//! and the stored times the grouped reads convert once per group order as text.
//!
//! **Measured** (`jkb serve` op log, 2026-12-24): a one-session `session.summary` cost about 360 ms of
//! its own time with nothing contending, the same as a whole screen's, and 10-28 s under a land
//! run's load — holding the reader every other client queued on. Its cost was the whole-database
//! reads: every unfinished task's work state over a graph read with one span analysis per design, and
//! the per-row time conversion of every status, workflow and review row.

use std::path::Path;

use rusqlite::params;

use super::{bind, claim, hint, registry, with, ISO, MIN, S1, S2, T0};
use crate::location::set_facet;
use crate::plan_audit::{self, Allowed, Rule};
use crate::task::{create, NewTask, Under};
use crate::timeline::summary::{self as summary, HoldFacts, FACET_SWARM_LEAD};
use crate::Db;
use jkb_types::ItemId;

/// How much history the fixture carries besides the two sessions' own work.
#[derive(Debug, Clone, Copy)]
pub(super) struct Noise {
    /// Designs, each with a span staged into its own plan's step and a pending change in it.
    designs: usize,
    /// Tasks under those plans.
    tasks: usize,
    /// Status transitions and workflow transitions each, by other actors.
    transitions: usize,
    /// Review facts by other actors.
    reviews: usize,
    /// Other sessions in the registry.
    sessions: usize,
    /// Subagent activity rows of those sessions.
    activity: usize,
    /// Chunk items of [`CHUNK_BYTES`] of text each, as an onboarded repository's ingested files
    /// leave: what a statement that scans `items` walks through, since every row's content comes
    /// before its claim columns.
    content: usize,
    /// Messages on [`NOISE_TOPIC`].
    messages: usize,
}

/// The documents the content-noise chunks are contained under.
const DOCUMENTS: usize = 4;

/// The tasks under no plan step.
const UNPLANNED: usize = 3;

/// The topic the noise's messages are on, and the consumer group behind them (also kept on the
/// run-request index).
pub(super) const NOISE_TOPIC: &str = "noise/events";
pub(super) const NOISE_GROUP: &str = "noise-consumer";

/// How much text each content-noise chunk holds.
const CHUNK_BYTES: usize = 16 * 1024;

impl Noise {
    /// What the gate builds at scale 1: small, since the statement counts do not depend on it.
    pub(super) const UNIT: Self = Self {
        designs: 2,
        tasks: 30,
        transitions: 600,
        reviews: 50,
        sessions: 3,
        activity: 20,
        content: 20,
        messages: 12,
    };
    /// About the operator's database (a guess: it could not be opened from the container), for the
    /// wall-clock test run by hand. The content is about four onboarded repositories' worth (about
    /// 125 MB of chunk text): the table that grew on 2026-12-25, when `session.summary` went from
    /// 360 ms to 5-23 s.
    const OPERATOR: Self = Self {
        designs: 40,
        tasks: 3_000,
        transitions: 60_000,
        reviews: 5_000,
        sessions: 300,
        activity: 2_000,
        content: 8_000,
        messages: 2_000,
    };

    const fn times(self, scale: usize) -> Self {
        Self {
            designs: self.designs * scale,
            tasks: self.tasks * scale,
            transitions: self.transitions * scale,
            reviews: self.reviews * scale,
            sessions: self.sessions * scale,
            activity: self.activity * scale,
            content: self.content * scale,
            messages: self.messages * scale,
        }
    }
}

/// The registry session `i` of the noise.
fn other_session(i: usize) -> String {
    format!("33333333-aaaa-4bbb-8ccc-{i:012}")
}

/// `n` tasks claimed by `session`, all in one swarm group led by the first, with a subagent of the
/// session bound to the lead and a workflow move on each: what a coordinator holds.
fn holding(db: &Db, session: &'static str, prefix: &str, n: usize) -> Vec<ItemId> {
    let prefix = prefix.to_owned();
    db.write_txn("t", move |c, m| {
        registry(c, session, T0);
        let mut ids = Vec::new();
        for i in 0..n {
            let uid = format!("task:{prefix}-{i}");
            ids.push(create(
                c,
                m,
                &NewTask::new(uid.clone(), uid, Under::inbox_of("t")),
            )?);
        }
        let lead = format!("task:{prefix}-0");
        for (i, id) in ids.iter().enumerate() {
            claim(c, *id, session, T0 + i64::try_from(i).unwrap());
            set_facet(c, m, *id, FACET_SWARM_LEAD, &lead)?;
            crate::workflow::store::fire(
                c,
                m,
                *id,
                crate::workflow::WorkflowEvent::SubmitDesign,
                &crate::workflow::store::Actor::operator(),
                None,
                None,
                None,
            )?;
        }
        bind(c, session, &format!("{prefix}-implementer"), ids[0]);
        Ok(ids)
    })
    .unwrap()
}

/// The slow shape, at `noise`: two live sessions holding 5 and 12 tasks (each one swarm group with a
/// lead and one bound subagent), and the history of everyone else. The sessions' own work is built
/// through the real write paths; the bulk history is inserted in one statement a table, stamped by
/// the same formatter the writers use (which `stored_transition_times_order_as_text` pins), since
/// the statement counts below do not depend on how it was written.
pub(super) fn slow_summary_fixture(path: &Path, noise: Noise) {
    let db = Db::open(path).unwrap();
    holding(&db, S1, "one", 5);
    holding(&db, S2, "two", 12);
    let mut steps = Vec::new();
    let mut first_plan = None;
    for d in 0..noise.designs {
        let (design, plan_uid, step) =
            crate::work_state::tests::a_plan_with_a_pending_change(&db, &format!("Design {d}"));
        steps.push(step);
        first_plan.get_or_insert((design, plan_uid));
    }
    with(&db, move |c, m| {
        let mut noise_ids = Vec::new();
        // A sprint holds at most `SPRINT_OPEN_CAP` open tasks; the rest of a large fixture's go to
        // the inbox, so the operator-sized one builds at all.
        let per_step = crate::plan::SPRINT_OPEN_CAP / 2;
        for i in 0..noise.tasks {
            let step = if i < steps.len() * per_step {
                steps.get(i % steps.len())
            } else {
                None
            };
            let under = match step {
                Some(step) => Under::Parent(crate::item::id_for_uid(c, step).unwrap().unwrap()),
                None => Under::inbox_of("t"),
            };
            let uid = format!("task:noise-{i}");
            // Bulk history, not a filing: past the sprint cap by design, so exempt from it.
            let mut spec = NewTask::new(uid.clone(), uid, under);
            spec.over_cap = crate::task::OverCap::Exempt;
            noise_ids.push(create(c, m, &spec).unwrap());
        }
        let first = noise_ids.first().map_or(1, |i| i.get());
        let count = i64::try_from(noise_ids.len().max(1)).unwrap();
        let fill = |sql: &str, n: usize| {
            c.execute(sql, params![i64::try_from(n).unwrap(), first, count, T0])
                .unwrap();
        };
        // Each a counted run `k`, its item one of the noise tasks, its time a second apart.
        let at = "strftime('%Y-%m-%dT%H:%M:%fZ', (?4 + k * 1000) / 1000.0, 'unixepoch')";
        fill(
            &format!(
                "WITH RECURSIVE n(k) AS (SELECT 0 UNION ALL SELECT k + 1 FROM n WHERE k + 1 < ?1)
                 INSERT INTO task_transitions (txn_id, item_id, at, event, from_status, to_status,
                                               agent_id)
                 SELECT 'noise', ?2 + k % ?3, {at}, 'start', 'open', 'in_progress',
                        CASE k % 3 WHEN 0 THEN 'agent:noise-' || (k % 97)
                                   WHEN 1 THEN 'claude-session:' || (k % 89)
                                   ELSE 'session:7@noise-' || (k % 83) || ':/w' END
                   FROM n"
            ),
            noise.transitions,
        );
        fill(
            &format!(
                "WITH RECURSIVE n(k) AS (SELECT 0 UNION ALL SELECT k + 1 FROM n WHERE k + 1 < ?1)
                 INSERT INTO workflow_transitions (txn_id, item_id, at, event, from_phase, to_phase,
                                                   role, actor)
                 SELECT 'noise', ?2 + k % ?3, {at}, 'submit_design', 'design', 'design_review',
                        'implementer', 'jkb-implementer@noise-' || (k % 97)
                   FROM n"
            ),
            noise.transitions,
        );
        fill(
            &format!(
                "WITH RECURSIVE n(k) AS (SELECT 0 UNION ALL SELECT k + 1 FROM n WHERE k + 1 < ?1)
                 INSERT INTO reviews (item_id, kind, ns, sha, actor, txn_id, at)
                 SELECT ?2 + k % ?3, 'waived', NULL, 'sha' || k, 'jkb-reviewer@noise-' || (k % 31),
                        'noise', {at}
                   FROM n"
            ),
            noise.reviews,
        );
        // Chunks of prose-like text (a word list repeated, not one long token), in no namespace.
        c.execute(
            "WITH RECURSIVE n(k) AS (SELECT 0 UNION ALL SELECT k + 1 FROM n WHERE k + 1 < ?1)
             INSERT INTO items (uid, kind, content)
             SELECT 'chunk:noise-' || k, 'chunk',
                    substr(replace(hex(zeroblob(?2)), '00',
                                   'the chunk text of an ingested file ' || (k % 97) || ' '),
                           1, ?2)
               FROM n",
            params![
                i64::try_from(noise.content).unwrap(),
                i64::try_from(CHUNK_BYTES).unwrap()
            ],
        )
        .unwrap();
        polled_noise(c, m, noise);
        noise_sessions(c, m, noise, first_plan.as_ref());
    });
}

/// The other sessions of the noise: each with its registry row and [`session_history`], and the
/// subagent activity spread over them.
fn noise_sessions(
    c: &rusqlite::Connection,
    m: &crate::WriteMeta,
    noise: Noise,
    play: Option<&(String, String)>,
) {
    for i in 0..noise.sessions {
        registry(c, &other_session(i), T0);
        session_history(c, m, &other_session(i), i, play);
    }
    for i in 0..noise.activity {
        c.execute(
            "INSERT INTO claude_subagent_activity (session, agent_id, agent_type, started_at,
                                                   last_active)
             VALUES (?1, ?2, 'implementer', ?3, ?3)",
            params![
                other_session(i % noise.sessions.max(1)),
                format!("noise-agent-{i}"),
                T0
            ],
        )
        .unwrap();
    }
}

/// The history one other session leaves besides its live process row: an ended process row, a
/// name, a launch record on `play`'s plan (a design and its plan), and a finished swarm group with
/// a lead tag whose lead a subagent of the session is bound to — killed, so its activity row has no
/// end. Every one of these a read of the whole registry, of every binding or of every launch walks,
/// so at four times the sessions it walks four times as many.
fn session_history(
    c: &rusqlite::Connection,
    m: &crate::WriteMeta,
    session: &str,
    i: usize,
    play: Option<&(String, String)>,
) {
    c.execute(
        &format!(
            "INSERT INTO {SESSIONS} (session, pid, instance, cwd, started_at, start_source, seen_at,
                                     process_started_at, ended_at, end_reason)
             VALUES (?1, '8', 'h', '/w', ?2, 'startup', ?2, ?2, ?2 + 1, 'other')"
        ),
        params![session, T0 - MIN],
    )
    .unwrap();
    c.execute(
        &format!("INSERT INTO {NAMES} (session, operator_name, updated_at) VALUES (?1, ?2, ?3)"),
        params![session, format!("Noise session {i}"), T0],
    )
    .unwrap();
    if let Some((design, plan)) = play {
        crate::design::prompts::record(
            c,
            m,
            &crate::design::prompts::RecordPrompt {
                design: design.clone(),
                session: session.to_owned(),
                cwd: "/w".to_owned(),
                launch: crate::design::Launch::Play,
                subject: Some(plan.clone()),
                quote: None,
                title: format!("Play: noise {i}"),
            },
        )
        .unwrap();
    }
    let lead = format!("task:noise-group-{i}-0");
    let mut group = Vec::new();
    for k in 0..2 {
        let uid = format!("task:noise-group-{i}-{k}");
        let id = create(c, m, &NewTask::new(uid.clone(), uid, Under::inbox_of("t"))).unwrap();
        set_facet(c, m, id, FACET_SWARM_LEAD, &lead).unwrap();
        crate::task::set_status(c, m, id, jkb_types::TaskStatus::Done).unwrap();
        group.push(id);
    }
    let agent = format!("noise-bound-{i}");
    bind(c, session, &agent, group[0]);
    c.execute(
        &format!(
            "INSERT INTO {ACTIVITY} (session, agent_id, agent_type, started_at, last_active)
             VALUES (?1, ?2, 'implementer', ?3, ?3)"
        ),
        params![session, agent, T0],
    )
    .unwrap();
}

/// The registry tables the noise writes.
const SESSIONS: &str = "claude_sessions"; // harness-leak: the registry tables the fixture fills
const NAMES: &str = "claude_session_names"; // harness-leak: as above
const ACTIVITY: &str = "claude_subagent_activity"; // harness-leak: as above

/// What the other polled ops read beyond the summary's history: the chunks' documents, tasks under
/// no plan step, and messages on a topic with consumer groups behind them.
fn polled_noise(c: &rusqlite::Connection, m: &crate::WriteMeta, noise: Noise) {
    // Each chunk contained under one of a few documents, in fragment order, as ingestion
    // leaves them: the edges a design graph read walks past.
    c.execute(
        "WITH RECURSIVE n(k) AS (SELECT 0 UNION ALL SELECT k + 1 FROM n WHERE k + 1 < ?1)
         INSERT INTO items (uid, kind, content)
         SELECT 'document:noise-' || k, 'document', 'an ingested file ' || k FROM n",
        [i64::try_from(DOCUMENTS).unwrap()],
    )
    .unwrap();
    c.execute(
        "INSERT INTO containment (child_item_id, parent_item_id, position)
         SELECT ch.id, d.id, CAST(substr(ch.uid, 13) AS INTEGER)
           FROM items ch
           JOIN items d ON d.uid = 'document:noise-' || (CAST(substr(ch.uid, 13) AS INTEGER) % ?1)
          WHERE ch.uid LIKE 'chunk:noise-%'",
        [i64::try_from(DOCUMENTS).unwrap()],
    )
    .unwrap();
    // A few tasks that escaped every plan step, as `task.unplanned` lists them.
    for i in 0..UNPLANNED {
        let uid = format!("task:unplanned-{i}");
        let id = create(c, m, &NewTask::new(uid.clone(), uid, Under::inbox_of("t"))).unwrap();
        crate::containment::uncontain(c, m, id).unwrap();
    }
    // Messages on one topic with a consumer group behind them, and the run-request index's
    // group: what `mq.poll` reads.
    crate::mq::topic_create(c, m, NOISE_TOPIC, &crate::mq::TopicSpec::default(), T0).unwrap();
    crate::mq::group_create(
        c,
        m,
        NOISE_TOPIC,
        NOISE_GROUP,
        crate::mq::Start::FromStart,
        T0,
    )
    .unwrap();
    for i in 0..noise.messages {
        crate::mq::send(
            c,
            m,
            NOISE_TOPIC,
            &crate::mq::Draft {
                key: format!("k{}", i % 7),
                kind: "noise".to_owned(),
                payload: serde_json::json!({ "n": i }),
                ttl_ms: None,
                producer: "noise".to_owned(),
            },
            T0,
        )
        .unwrap();
    }
    crate::exec::index_group_create(c, m, NOISE_GROUP, crate::mq::Start::FromStart, T0).unwrap();
}

/// Every statement `summaries` runs for `hints`, on its own connection to the fixture at `path`.
fn statements(path: &Path, hints: &[summary::SessionHint]) -> Vec<String> {
    plan_audit::traced(path, |conn| run_summary(conn, hints)).1
}

fn run_summary(conn: &crate::Conn<'_>, hints: &[summary::SessionHint]) {
    let cards = summary::summaries(conn, hints, &[], T0 + 10 * MIN).unwrap();
    assert_eq!(cards.len(), hints.len());
}

/// The findings a summary is known to have, each with why. A new one fails
/// [`a_summary_scans_no_large_table`] until it is added here on purpose.
const SUMMARY_ALLOWED: &[Allowed] = &[
    Allowed {
        op: "session.summary",
        fragment: "FROM exec_requests r LEFT JOIN exec_delivery d ON d.request_id = r.id",
        table: "exec_requests",
        rule: Rule::Scan,
        why: "Activity::read: every session's newest run request, a whole-history group-by read \
              once a summary (not once a card), by the session index; bounding it to the named \
              sessions is deferred until the op log shows it matters",
    },
    Allowed {
        op: "session.summary",
        fragment: "GROUP BY t.agent_id",
        table: "task_transitions",
        rule: Rule::RowWalk,
        why: "timeline::last_event_reads' status arm: each actor's newest status move, a covering \
              walk of the status log that looks each row's item up; bounding it to the named \
              sessions is deferred with Activity::read's",
    },
    Allowed {
        op: "session.summary",
        fragment: GRAPH_NODES,
        table: "items",
        rule: Rule::KindRange,
        why: GRAPH_NODES_WHY,
    },
    Allowed {
        op: "session.summary",
        fragment: BINDINGS,
        table: BINDINGS_TABLE,
        rule: Rule::RegistryScan,
        why: BINDINGS_WHY,
    },
    Allowed {
        op: "session.summary",
        fragment: "AND i.claimant_id IS NULL",
        table: "items",
        rule: Rule::KindRange,
        why: "the autonomy watch's frontier for a switched-on session's repo, a query-engine \
              statement (`Query::evaluate`) that reads each task's row for its claim: bounding the \
              engine's kind term is its own change",
    },
];

/// The design graph's designs, plans and steps (`Snapshot::read_graph`): a range of the kind index
/// read row by row, for the content a plan view names them by.
pub(super) const GRAPH_NODES: &str = "FROM items WHERE kind IN (?1, ?2, ?3)";
pub(super) const GRAPH_NODES_WHY: &str =
    "the design graph's designs, plans and steps: few, and their content is read";

/// Every binding (`timeline::Bindings::read`), for attribution.
pub(super) const BINDINGS: &str =
    "SELECT session, agent_id, item_id FROM agent_bindings ORDER BY session, agent_id";
pub(super) const BINDINGS_TABLE: &str = "agent_bindings";
pub(super) const BINDINGS_WHY: &str =
    "`Bindings::read`: every binding, which attributes an old transition to the session its actor \
     spoke for; bounding it is a retention decision, deferred";

/// **The detector the stall asked for, at test time.** No statement of a summary — for one session,
/// or for every live session, with one of them switched to work autonomously — reads more of a
/// table that grows with the store than its answer needs ([`plan_audit`]'s rules), except what
/// [`SUMMARY_ALLOWED`] names. Before, `held_claims` planned as `SCAN items` (walking every item's
/// content to reach its claim columns), the autonomy watch's delivered read as `SCAN d` over
/// `exec_delivery`, and the design graph's containment join loaded one item row per chunk.
#[test]
fn a_summary_scans_no_large_table() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jkb.db");
    let noise = Noise::UNIT;
    slow_summary_fixture(&path, noise);
    switch_on(&path, &[S1]);
    let mut every = vec![hint(S1), hint(S2)];
    every.extend((0..noise.sessions).map(|i| hint(&other_session(i))));
    for hints in [vec![hint(S1)], every] {
        let read = plan_audit::plans(&path, |conn| run_summary(conn, &hints));
        plan_audit::assert_clean("session.summary", &read, "claimant_id", SUMMARY_ALLOWED);
        assert!(
            read.iter().any(|(sql, _)| sql.contains("JOIN containment")),
            "the trace saw no containment read: the detector is blind to the graph"
        );
    }
}

/// **The slow shape's reproduction.** A one-session summary runs the same statements however much
/// history the database holds — four times the designs, tasks, transitions, reviews and sessions
/// change nothing — within a budget of its holds and sessions, and none of them reads a design's
/// CRDT. Before the work states were read for the held tasks alone, every summary ran one span
/// analysis per design (`a` and `c` failed).
#[test]
fn a_summary_costs_what_it_names_not_the_history() {
    let mut counts = Vec::new();
    let mut work = Vec::new();
    for scale in [1, 4] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jkb.db");
        slow_summary_fixture(&path, Noise::UNIT.times(scale));
        let ran = statements(&path, &[hint(S1)]);
        work.push(plan_audit::steps(&path, |conn| {
            run_summary(conn, &[hint(S1)]);
        }));
        // (c) Nothing of a design's text: its updates and snapshots are what a span analysis loads.
        let crdt: Vec<&String> = ran
            .iter()
            .filter(|s| s.contains("design_updates") || s.contains("design_snapshots"))
            .collect();
        assert!(crdt.is_empty(), "a summary read a design's CRDT: {crdt:#?}");
        counts.push(ran.len());
    }
    // (a) The same statements at both scales.
    assert_eq!(
        counts[0], counts[1],
        "the statement count grew with the history"
    );
    // (b) Within 40 + 6 a hold + 12 a session: S1 holds 5.
    let budget = 40 + 6 * 5 + 12;
    assert!(
        counts[0] <= budget,
        "{} statements for one session of 5 holds; the budget is {budget}",
        counts[0]
    );
    // (d) No statement's work grows with the history, but what SUMMARY_GROWS names: a keyed read
    // fed a key set that grows (every session that ever bound a subagent) plans as a search at any
    // size, and only its work shows it.
    let grew = plan_audit::growth("session.summary", &work[0], &work[1], SUMMARY_GROWS);
    assert!(
        grew.is_empty(),
        "a summary's work grew with the history: {grew:#?}"
    );
    assert!(
        work[0].keys().any(|sql| sql.contains("claimant_id")),
        "the step trace saw no claims read: it is blind"
    );
}

/// The statements whose work a summary lets grow with the history, each with why: the whole-history
/// group-bys [`SUMMARY_ALLOWED`] already names, and every binding. A statement that names no
/// [`plan_audit::LARGE`] or registry table is listed under the table `""`.
const SUMMARY_GROWS: &[Allowed] = &[
    Allowed {
        op: "session.summary",
        fragment: "FROM exec_requests r LEFT JOIN exec_delivery d ON d.request_id = r.id",
        table: "exec_requests",
        rule: Rule::Grows,
        why: ACTIVITY_WHY,
    },
    Allowed {
        op: "session.summary",
        fragment: "max(id) FROM workflow_transitions GROUP BY actor",
        table: "",
        rule: Rule::Grows,
        why: ACTIVITY_WHY,
    },
    Allowed {
        op: "session.summary",
        fragment: "max(id) FROM review_rounds GROUP BY actor",
        table: "",
        rule: Rule::Grows,
        why: ACTIVITY_WHY,
    },
    Allowed {
        op: "session.summary",
        fragment: "GROUP BY agent_id",
        table: "task_transitions",
        rule: Rule::Grows,
        why: ACTIVITY_WHY,
    },
    Allowed {
        op: "session.summary",
        fragment: "GROUP BY t.agent_id",
        table: "task_transitions",
        rule: Rule::Grows,
        why: LAST_EVENTS_WHY,
    },
    Allowed {
        op: "session.summary",
        fragment: "GROUP BY w.actor",
        table: "items",
        rule: Rule::Grows,
        why: LAST_EVENTS_WHY,
    },
    Allowed {
        op: "session.summary",
        fragment: "LEFT JOIN review_rounds rr ON v.kind = 'recorded' AND rr.ns = v.ns GROUP BY 1",
        table: "items",
        rule: Rule::Grows,
        why: LAST_EVENTS_WHY,
    },
    Allowed {
        op: "session.summary",
        fragment: BINDINGS,
        table: BINDINGS_TABLE,
        rule: Rule::Grows,
        why: BINDINGS_WHY,
    },
];

const ACTIVITY_WHY: &str = "Activity::read: each actor's (and each session's) newest event, a \
    whole-history group-by read once a summary; bounding it to the named sessions is deferred, as \
    SUMMARY_ALLOWED says";
const LAST_EVENTS_WHY: &str = "timeline::last_event_reads: each actor's newest status move, \
    workflow move and review, whole-history group-bys; bounding them is deferred with \
    Activity::read's";

/// **The plan pin** of the held tasks' changelog arm: a covering search of the partial index of the
/// claim-family rows (V067), never every change logged against a task.
#[test]
fn the_touched_changelog_arm_reads_only_claim_rows() {
    let db = super::db();
    let plan: Vec<String> = db
        .read(|c| {
            let mut stmt = c.prepare(&format!(
                "EXPLAIN QUERY PLAN {}",
                summary::touched_many_sql()
            ))?;
            let nulls = std::iter::repeat_n(rusqlite::types::Null, stmt.parameter_count());
            let rows = stmt
                .query_map(rusqlite::params_from_iter(nulls), |r| r.get::<_, String>(3))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .unwrap();
    assert!(
        plan.iter().any(|l| l
            == "SEARCH changelog USING COVERING INDEX idx_changelog_claims (entity_type=? AND entity_id=? AND op=?)"),
        "the changelog arm: {plan:#?}"
    );
    assert!(
        !plan.iter().any(|l| l.contains("idx_changelog_entity")),
        "the changelog arm reads every change of a task: {plan:#?}"
    );
}

/// Switch `sessions` to work autonomously in one repo.
fn switch_on(path: &Path, sessions: &[&'static str]) {
    let db = Db::open(path).unwrap();
    let sessions = sessions.to_vec();
    db.write_txn("t", move |c, m| {
        for s in &sessions {
            crate::autonomy::set(
                c,
                m,
                &crate::workflow::store::Actor::operator(),
                s,
                Some(crate::autonomy::Settings {
                    repo: "r".to_owned(),
                    idle_after_ms: crate::autonomy::IDLE_AFTER_DEFAULT_MS,
                }),
                T0,
            )?;
        }
        Ok(())
    })
    .unwrap();
}

/// A session switched to work autonomously costs its summary a fixed number of statements more,
/// whatever the history, and never a second build of its card: the watch reads the card the summary
/// built. Two sessions switched on for one repo read its frontier once. Before, each switched-on card
/// built itself again for its watch, as many statements as the card itself.
#[test]
fn a_switched_on_session_s_watch_reuses_its_card_and_the_repo_s_frontier() {
    let mut deltas = Vec::new();
    for scale in [1, 4] {
        let measure = |on: &[&'static str], hints: &[summary::SessionHint]| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("jkb.db");
            slow_summary_fixture(&path, Noise::UNIT.times(scale));
            switch_on(&path, on);
            statements(&path, hints).len()
        };
        let one_off = measure(&[], &[hint(S1)]);
        let one_on = measure(&[S1], &[hint(S1)]);
        let two_off = measure(&[], &[hint(S1), hint(S2)]);
        let two_on = measure(&[S1, S2], &[hint(S1), hint(S2)]);
        deltas.push((one_on - one_off, two_on - two_off));
    }
    // The same at both scales.
    assert_eq!(
        deltas[0], deltas[1],
        "the watch's cost grew with the history"
    );
    let (one, two) = deltas[0];
    // A fixed handful: far under the card's own 40 + 6 a hold.
    assert!(
        one <= 25,
        "{one} statements for one switched-on session's watch"
    );
    // The second session adds its own facts but not the frontier again.
    assert!(
        two < 2 * one,
        "two sessions on one repo cost {two}, twice one's {one}: the frontier was read twice"
    );
}

/// Give `session` a strategy scoped to the repository its holds are in, and return that key.
fn grant_on(path: &Path, session: &'static str) -> String {
    let db = Db::open(path).unwrap();
    db.write_txn("t", move |c, m| {
        let held = summary::summaries(c, &[hint(session)], &[], T0)?;
        let uid = held[0].holds[0].uid.clone();
        let id = crate::item::id_for_uid(c, &uid)?.unwrap();
        let repo = crate::plan::repo_of_task(c, id)?.expect("the holds are in a repository");
        crate::ns::ensure(c, m, &format!("repos/{repo}"))?;
        crate::claude_session::strategy::set(
            c,
            m,
            session,
            Some("autonomous"),
            std::slice::from_ref(&repo),
            &crate::workflow::store::Actor::operator(),
        )?;
        Ok(repo)
    })
    .unwrap()
}

/// A session with a strategy costs its card a fixed number of statements more, however many tasks
/// it holds and whatever the history: each hold's grant is answered from the strategy its hold read
/// and the grant the card read, with the repositories read once for all of them. Before, each hold
/// asked `current_for` afresh — its strategy, the grant, its repository's container walk and its
/// claim again, about eight statements a hold — so S2's 12 holds cost more than S1's 5.
#[test]
fn a_session_grant_costs_its_card_a_fixed_number_of_statements() {
    let mut deltas = Vec::new();
    for scale in [1, 4] {
        for session in [S1, S2] {
            let measure = |granted: bool| {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("jkb.db");
                slow_summary_fixture(&path, Noise::UNIT.times(scale));
                if granted {
                    grant_on(&path, session);
                }
                let ran = statements(&path, &[hint(session)]);
                ran.len()
            };
            deltas.push((scale, session, measure(true) - measure(false)));
        }
    }
    let first = deltas[0].2;
    for (scale, session, delta) in &deltas {
        assert_eq!(
            *delta, first,
            "a strategy cost {session}'s card {delta} statements at scale {scale}, {first} for \
             S1's 5 holds: its cost grew with the holds or the history ({deltas:?})"
        );
    }
    assert!(first <= 3, "{first} statements for a session's strategy");
}

/// The wall clock on a fixture about the operator's size, in a release build: a one-session summary
/// under 30 ms and a 20-session one under 100 ms. Run by hand
/// (`./scripts/test.sh --release -p jkb-core --lib -- --ignored summary_wall_clock`), never in the
/// gate; the live target is judged on the op log after deployment.
#[test]
#[ignore = "a release-build timing on a large fixture, run by hand"]
fn summary_wall_clock_on_the_fixture() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jkb.db");
    slow_summary_fixture(&path, Noise::OPERATOR);
    let conn = crate::db::open(&path, &crate::in_tree_registry().unwrap()).unwrap();
    let time = |hints: &[summary::SessionHint]| {
        // Warm the statement cache and the page cache first, as a daemon's reader is.
        summary::summaries(&crate::Conn::for_test(&conn), hints, &[], T0).unwrap();
        let began = std::time::Instant::now();
        summary::summaries(&crate::Conn::for_test(&conn), hints, &[], T0).unwrap();
        began.elapsed()
    };
    let one = time(&[hint(S1)]);
    let mut twenty = vec![hint(S1), hint(S2)];
    twenty.extend((0..18).map(|i| hint(&other_session(i))));
    let screen = time(&twenty);
    eprintln!("summary wall clock: one session {one:?}, twenty sessions {screen:?}");
    assert!(one.as_millis() < 30, "one session: {one:?}");
    assert!(screen.as_millis() < 100, "twenty sessions: {screen:?}");
}

/// The batched hold facts are the per-task reads they replaced, kept as the oracle, over tasks that
/// record each: none at all; a landing target and pull request, then an abandon (no target, the PR
/// kept); an abandon then a fresh target; two pull requests; waits on an open and a finished task;
/// and a touch from each source — a workflow move, a status move, a review, a binding, a claim, and a
/// claim taken and released (the changelog's, which outlives it).
#[test]
#[allow(clippy::too_many_lines)] // one fixture that shows every fact, then the comparison
fn batched_hold_facts_match_the_per_task_reads() {
    use crate::transition::{self, Labels};
    let db = super::db();
    let ids: Vec<ItemId> = db
        .write_txn("t", |c, m| {
            let mut ids = Vec::new();
            for i in 0..8 {
                let uid = format!("task:h{i}");
                ids.push(create(
                    c,
                    m,
                    &NewTask::new(uid.clone(), uid, Under::inbox_of("t")),
                )?);
            }
            let facts = crate::lifecycle::TaskFacts::default();
            let label = |onto: Option<&str>, pr: Option<i64>| Labels {
                onto: onto.map(str::to_owned),
                pr_number: pr,
                ..Labels::default()
            };
            // 1: a target and a PR, then an abandon.
            transition::note(c, m, ids[1], &facts, &label(Some("fleet/a"), Some(7)))?;
            c.execute(
                &format!(
                    "INSERT INTO task_transitions (txn_id, item_id, at, event, from_status,
                                                   to_status)
                     VALUES ('t', ?2, {ISO}, 'abandon', 'in_progress', 'open')"
                ),
                params![T0, ids[1].get()],
            )?;
            // 2: an abandon, then a fresh target.
            c.execute(
                &format!(
                    "INSERT INTO task_transitions (txn_id, item_id, at, event, from_status,
                                                   to_status)
                     VALUES ('t', ?2, {ISO}, 'abandon', 'in_progress', 'open')"
                ),
                params![T0, ids[2].get()],
            )?;
            transition::note(c, m, ids[2], &facts, &label(Some("fleet/b"), None))?;
            // 3: two PRs, the newer without a target, then a row with neither.
            transition::note(c, m, ids[3], &facts, &label(Some("fleet/c"), Some(3)))?;
            transition::note(c, m, ids[3], &facts, &label(None, Some(9)))?;
            transition::note(c, m, ids[3], &facts, &label(None, None))?;
            // 4: waits on an open task and a finished one.
            crate::edge::link(c, m, ids[4], ids[5], jkb_types::EdgeType::DependsOn, None)?;
            crate::edge::link(c, m, ids[4], ids[6], jkb_types::EdgeType::DependsOn, None)?;
            crate::task::set_status(c, m, ids[6], jkb_types::TaskStatus::Done)?;
            // 5: a workflow move; 6 a status move already; 7: a claim taken and let go, a review
            // and a binding.
            crate::workflow::store::fire(
                c,
                m,
                ids[5],
                crate::workflow::WorkflowEvent::SubmitDesign,
                &crate::workflow::store::Actor::operator(),
                None,
                None,
                None,
            )?;
            crate::claim::claim(c, m, ids[7], "agent:x")?;
            crate::claim::clear(c, m, ids[7])?;
            crate::reviews::waive(c, m, ids[7], "abc", "op")?;
            bind(c, S1, "sub-1", ids[7]);
            claim(c, ids[0], S1, T0 + 5 * MIN);
            Ok(ids)
        })
        .unwrap();
    let (batched, each) = db
        .read(move |c| {
            let batched = HoldFacts::read_many(c, &ids)?;
            let mut each = std::collections::HashMap::new();
            for id in &ids {
                each.insert(
                    *id,
                    HoldFacts {
                        touched_ms: summary::touched(c, *id)?,
                        onto: transition::land_target(c, *id)?,
                        pr: transition::history(c, *id)?
                            .into_iter()
                            .rev()
                            .find_map(|r| r.labels.pr_number),
                        waits_on: summary::waits_on(c, *id)?,
                        waits_since_ms: summary::waits_since(c, *id)?,
                        blocks: summary::blocks(c, *id)?,
                        status_moved_ms: summary::status_moved(c, *id)?,
                    },
                );
            }
            Ok((batched, each))
        })
        .unwrap();
    for (id, want) in &each {
        assert_eq!(
            &batched.get(id).cloned().unwrap_or_default(),
            want,
            "task {id}"
        );
    }
    // The fixture shows each fact, or it proves nothing.
    let facts: Vec<&HoldFacts> = each.values().collect();
    assert!(facts.iter().any(|f| f.onto.is_some()));
    assert!(facts.iter().any(|f| f.pr.is_some() && f.onto.is_none()));
    assert!(facts.iter().any(|f| f.waits_on.len() == 1));
    assert!(facts.iter().any(|f| f.blocks.len() == 1));
    assert!(facts.iter().any(|f| f.waits_since_ms.is_some()));
    assert!(facts.iter().any(|f| f.status_moved_ms.is_some()));
    assert_eq!(
        facts.iter().filter(|f| f.touched_ms.is_some()).count(),
        7,
        "every task but the one that only waits is touched"
    );
}

/// The stored times the grouped reads convert once per group (`ms(max(at))`) order as text: every
/// writer of the status log, the workflow log, the review facts and the review rounds stamps them
/// with the one fixed-width formatter, so the greatest text is the latest time. Pinned two ways: each
/// writer's statement names the formatter, and the rows the real write paths store have its shape.
#[test]
fn stored_transition_times_order_as_text() {
    every_writer_names_the_formatter();
    stored_rows_have_the_formatters_shape();
}

/// The tables whose stored times the grouped reads compare as text.
const TIMED: [&str; 4] = [
    "task_transitions",
    "workflow_transitions",
    "reviews",
    "review_rounds",
];

/// Every writer of [`TIMED`], in every crate's sources and the migrations (tests excluded), stamps
/// the row with the one formatter.
fn every_writer_names_the_formatter() {
    const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')";
    fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            if path.is_dir() {
                if name != "target" && name != "tests" {
                    walk(&path, out);
                }
            } else if (ext == "rs" && !name.ends_with("tests.rs")) || ext == "sql" {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(&crate::manifest_dir().join(".."), &mut files);
    let mut writers = 0;
    for path in &files {
        let text = std::fs::read_to_string(path).unwrap();
        // A file's own test module is not a writer.
        let text = text.split("#[cfg(test)]").next().unwrap_or("");
        for table in TIMED {
            let needle = format!("INSERT INTO {table}");
            for (at, _) in text.match_indices(&needle) {
                let rest = &text[at..];
                // `INTO reviews` is not `INTO reviews_…`: the name must end there.
                let next = rest[needle.len()..].chars().next();
                if !next.is_some_and(|c| c.is_whitespace() || c == '(') {
                    continue;
                }
                let end = rest.find(['"', ';']).unwrap_or(rest.len());
                let statement = &rest[..end];
                assert!(
                    statement.contains(NOW),
                    "{} writes {table} without the formatter: {statement}",
                    path.display()
                );
                writers += 1;
            }
        }
    }
    assert!(writers >= 6, "found {writers} writers; the scan is broken");
}

/// What the real write paths store in [`TIMED`] has the formatter's fixed-width shape.
fn stored_rows_have_the_formatters_shape() {
    let db = super::db();
    with(&db, |c, m| {
        let id = create(
            c,
            m,
            &NewTask::new("task:t".to_owned(), "t".to_owned(), Under::inbox_of("t")),
        )
        .unwrap();
        crate::task::set_status(c, m, id, jkb_types::TaskStatus::InProgress).unwrap();
        crate::workflow::store::fire(
            c,
            m,
            id,
            crate::workflow::WorkflowEvent::SubmitDesign,
            &crate::workflow::store::Actor::operator(),
            None,
            None,
            None,
        )
        .unwrap();
        let mut spec = NewTask::new("task:f".to_owned(), "f".to_owned(), Under::inbox_of("t"));
        spec.home = "reviews/r1/must-fix".to_owned();
        create(c, m, &spec).unwrap();
        crate::reviews::record(
            c,
            m,
            id,
            "reviews/r1",
            "abc",
            "op",
            crate::reviews::RoundSource::AnyNamespace,
        )
        .unwrap();
    });
    let stamps: Vec<(String, String)> = db
        .read(|c: &crate::Conn<'_>| {
            let mut out = Vec::new();
            for (table, column) in [
                ("task_transitions", "at"),
                ("workflow_transitions", "at"),
                ("reviews", "at"),
                ("review_rounds", "recorded_at"),
            ] {
                let mut stmt = c.prepare(&format!("SELECT {column} FROM {table}"))?;
                for v in stmt.query_map([], |r| r.get::<_, String>(0))? {
                    out.push((table.to_owned(), v?));
                }
            }
            Ok(out)
        })
        .unwrap();
    for table in TIMED {
        assert!(
            stamps.iter().any(|(t, _)| t == table),
            "the fixture wrote no {table} row"
        );
    }
    let shape = |s: &str| {
        let b = s.as_bytes();
        b.len() == 24
            && b.iter().enumerate().all(|(i, c)| match i {
                4 | 7 => *c == b'-',
                10 => *c == b'T',
                13 | 16 => *c == b':',
                19 => *c == b'.',
                23 => *c == b'Z',
                _ => c.is_ascii_digit(),
            })
    };
    for (table, stamp) in &stamps {
        assert!(
            shape(stamp),
            "{table} stored `{stamp}`, not the fixed-width shape"
        );
    }
}

mod polled;
