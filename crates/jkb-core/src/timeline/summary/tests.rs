use rusqlite::{params, Connection};

use super::{
    name_for_notification, summaries, AgentFacts, EndedFrom, LiveAgent, SessionCard, SessionHint,
    SessionName, MAX_SUMMARY_SESSIONS,
};
use crate::claude_session::names;
use crate::design::{self, prompts, Launch};
use crate::location::{set_facet, FACET_BRANCH, FACET_REPO};
use crate::roles::{self, Role};
use crate::task::{create, NewTask};
use crate::workflow::strategy::preset;
use crate::Db;
use jkb_types::ItemId;

const T0: i64 = 1_800_000_000_000;
const MIN: i64 = 60 * 1000;
const S1: &str = "11111111-aaaa-4bbb-8ccc-000000000001";
const S2: &str = "22222222-aaaa-4bbb-8ccc-000000000002";
const ISO: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', ?1 / 1000.0, 'unixepoch')";

fn db() -> Db {
    Db::open_in_memory().unwrap()
}

fn new_task(db: &Db, uid: &str, title: &str) -> ItemId {
    let (uid, title) = (uid.to_owned(), title.to_owned());
    db.write_txn("test", move |c, m| {
        create(
            c,
            m,
            &NewTask::new(uid, title, crate::task::Under::inbox_of("t")),
        )
    })
    .unwrap()
}

fn with(db: &Db, f: impl FnOnce(&Connection, &crate::WriteMeta) + Send + 'static) {
    db.write_txn("test", move |c, m| {
        f(c, m);
        Ok(())
    })
    .unwrap();
}

fn claim(c: &Connection, id: ItemId, session: &str, at: i64) {
    c.execute(
        &format!("UPDATE items SET claimant_id = ?2, claimed_at = {ISO} WHERE id = ?3"),
        params![at, format!("session:12@{session}:/tmp/wt"), id.get()],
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

fn registry(c: &Connection, session: &str, started: i64) {
    c.execute(
        "INSERT INTO claude_sessions (session, pid, instance, cwd, started_at, start_source, seen_at,
                                      process_started_at)
         VALUES (?1, '7', 'h', '/w', ?2, 'startup', ?2, ?2)",
        params![session, started],
    )
    .unwrap();
}

fn hint(session: &str) -> SessionHint {
    SessionHint {
        session: session.to_owned(),
        ..SessionHint::default()
    }
}

fn one(db: &Db, h: SessionHint, live: Vec<LiveAgent>) -> SessionCard {
    db.read(move |c| summaries(c, &[h], &live, T0 + 10 * MIN))
        .unwrap()
        .remove(0)
}

/// The session card lists a claim its attested calls made — its main agent's and a subagent's — as
/// claimed, straight from the owner: no binding, and no process row matched.
#[test]
fn a_claude_session_claim_is_a_claimed_hold_on_its_card() {
    let db = db();
    let a = new_task(&db, "task:a", "Alpha");
    let b = new_task(&db, "task:b", "Beta");
    with(&db, move |c, _| {
        registry(c, S1, T0);
        for (id, owner) in [
            (a, format!("claude-session:{S1}")),
            (b, format!("claude-session:{S1}:sub-1")),
        ] {
            c.execute(
                &format!("UPDATE items SET claimant_id = ?2, claimed_at = {ISO} WHERE id = ?3"),
                params![T0, owner, id.get()],
            )
            .unwrap();
        }
    });
    let card = one(&db, hint(S1), vec![]);
    let holds: Vec<(&str, bool)> = card
        .holds
        .iter()
        .map(|h| (h.uid.as_str(), h.claimed))
        .collect();
    assert_eq!(holds, vec![("task:a", true), ("task:b", true)]);
    assert!(one(&db, hint(S2), vec![]).holds.is_empty());
}

/// The first rung that exists names the session: the task it claims (with a count of the others),
/// then its design prompt, then its branch, then its repo and start time.
#[test]
fn a_session_is_named_by_the_first_rung_of_the_ladder_that_exists() {
    let db = db();
    let a = new_task(&db, "task:a", "Write the parser");
    let b = new_task(&db, "task:b", "Test the parser");
    with(&db, move |c, m| {
        registry(c, S1, T0);
        registry(c, S2, T0);
        claim(c, a, S1, T0);
        claim(c, b, S1, T0 + MIN);
        let d = design::create(
            c,
            m,
            "jkb",
            "The parser",
            "Some text.",
            &crate::design::Author::operator(),
        )
        .unwrap();
        prompts::record(
            c,
            m,
            &prompts::RecordPrompt {
                design: d.uid,
                session: S1.to_owned(),
                cwd: "/w".to_owned(),
                launch: Launch::Discuss,
                subject: None,
                quote: Some("The parser reads one token at a time".to_owned()),
                title: "The parser".to_owned(),
            },
        )
        .unwrap();
    });

    // Claims win over the prompt.
    let card = one(&db, hint(S1), Vec::new());
    assert_eq!(
        card.name,
        SessionName::Task {
            uid: "task:a".into(),
            title: "Write the parser".into(),
            more: 1
        }
    );
    assert_eq!(card.name.label(|_| String::new()), "Write the parser +1");
    assert!(card.prompt.is_some());

    // Released claims: the prompt names it.
    with(&db, move |c, _| {
        c.execute("UPDATE items SET claimant_id = NULL, claimed_at = NULL", [])
            .unwrap();
    });
    let card = one(&db, hint(S1), Vec::new());
    assert!(
        matches!(&card.name, SessionName::Prompt { launch, design_title, quote, .. }
            if launch == "discuss" && design_title == "The parser"
                && quote.as_deref() == Some("The parser reads one token at a time")),
        "{:?}",
        card.name
    );
    assert_eq!(
        card.name.label(|_| String::new()),
        "Discuss: The parser — \"The parser reads one token at a time\""
    );

    // No claim, no prompt: the branch its caller read, else its repo and start time.
    let card = one(
        &db,
        SessionHint {
            session: S2.into(),
            branch: Some("feat/x".into()),
            repo: Some("jkb".into()),
        },
        Vec::new(),
    );
    assert_eq!(
        card.name,
        SessionName::Branch {
            branch: "feat/x".into()
        }
    );
    let card = one(
        &db,
        SessionHint {
            session: S2.into(),
            branch: None,
            repo: Some("jkb".into()),
        },
        Vec::new(),
    );
    assert_eq!(
        card.name,
        SessionName::Started {
            repo: Some("jkb".into()),
            started_at_ms: Some(T0)
        }
    );
    assert_eq!(
        card.name.label(|_| "14:02".into()),
        "jkb session, started 14:02"
    );
}

/// A session's holds are its claimed tasks, then the tasks only its subagents are bound to, each with
/// its phase and the strategy it runs — the default until it pins one, its pinned one after.
#[test]
fn holds_carry_phase_and_the_strategy_with_its_toggles() {
    let db = db();
    let a = new_task(&db, "task:a", "Claimed");
    let b = new_task(&db, "task:b", "Bound only");
    with(&db, move |c, _| {
        registry(c, S1, T0);
        claim(c, a, S1, T0);
        bind(c, S1, "agent-x", b);
        let spec = preset("coordinated").unwrap().to_json().unwrap();
        c.execute(
            &format!(
                "INSERT INTO workflow_transitions (txn_id, item_id, at, event, from_phase, to_phase,
                                                   role, actor, reason, spec)
                 VALUES ('t', ?2, {ISO}, 'set_strategy', 'design', 'implement', 'operator',
                         'operator', 'coordinated', ?3)"
            ),
            params![T0, b.get(), spec],
        )
        .unwrap();
    });
    let card = one(&db, hint(S1), Vec::new());
    let uids: Vec<(&str, bool)> = card
        .holds
        .iter()
        .map(|h| (h.uid.as_str(), h.claimed))
        .collect();
    assert_eq!(uids, [("task:a", true), ("task:b", false)]);

    let a = &card.holds[0];
    assert_eq!(a.phase.as_deref(), Some("design"));
    let s = a.strategy.as_ref().unwrap();
    assert_eq!(
        (s.name.as_str(), s.pinned),
        ("design-reviewed", false),
        "an unpinned task runs the default, and says so"
    );
    assert_eq!(
        s.describe,
        "The operator approves each design and lands each task."
    );
    assert_eq!(
        s.phases,
        [
            "design",
            "design_review",
            "implement",
            "review",
            "landable",
            "landed"
        ]
    );
    let toggles: Vec<(&str, Vec<&str>)> = s
        .toggles
        .iter()
        .map(|t| {
            (
                t.name.as_str(),
                t.roles.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    assert_eq!(
        toggles,
        [
            ("approves_design", vec!["operator"]),
            ("lands", vec!["operator"]),
            ("edits_design", vec!["operator"])
        ]
    );
    assert!(
        s.toggles[2].phases.is_empty(),
        "design-reviewed lets no coordinator edit designs"
    );
    assert_eq!(s.self_approval, "refuse");
    assert_eq!((s.repeated_rounds, s.repeated_scope.as_str()), (2, "file"));

    let b = &card.holds[1];
    assert_eq!(b.phase.as_deref(), Some("implement"));
    assert_eq!(b.bound_agents, ["agent-x"]);
    let s = b.strategy.as_ref().unwrap();
    assert_eq!((s.name.as_str(), s.pinned), ("coordinated", true));
    assert_eq!(s.toggles[0].roles, ["operator", "coordinator"]);
    assert_eq!(s.toggles[2].roles, ["operator", "coordinator"]);
    assert_eq!(s.toggles[2].phases, ["design_review"]);
}

/// A *Discuss* whose prompt recorded no quote (one recorded before quotes were) is named by its
/// design alone, and its name carries no `quote` field: the wire only ever adds.
#[test]
fn a_discuss_without_a_recorded_quote_is_named_by_its_design() {
    let name = SessionName::Prompt {
        launch: "discuss".into(),
        design: "design:x".into(),
        design_title: "The parser".into(),
        title: "The parser".into(),
        subject: None,
        quote: None,
    };
    assert_eq!(name.label(|_| String::new()), "Discuss: The parser");
    assert!(serde_json::to_value(&name).unwrap().get("quote").is_none());
    let older: SessionName = serde_json::from_value(serde_json::json!({
        "rung": "prompt", "launch": "discuss", "design": "design:x",
        "design_title": "The parser", "title": "The parser", "subject": null
    }))
    .unwrap();
    assert_eq!(
        older, name,
        "an older answer, without the field, still reads"
    );
}

/// A stored strategy this binary cannot read is reported on its hold, and the rest of the summary
/// still answers: refused for that task, never replaced by a guess.
#[test]
fn an_unreadable_strategy_is_reported_not_guessed() {
    let db = db();
    let a = new_task(&db, "task:a", "Claimed");
    with(&db, move |c, _| {
        claim(c, a, S1, T0);
        c.execute(
            &format!(
                "INSERT INTO workflow_transitions (txn_id, item_id, at, event, to_phase, role, actor,
                                                   reason, spec)
                 VALUES ('t', ?2, {ISO}, 'set_strategy', 'design', 'operator', 'operator', 'x',
                         '{{\"graph\":\"design-gate\",\"from_the_future\":1}}')"
            ),
            params![T0, a.get()],
        )
        .unwrap();
    });
    let card = one(&db, hint(S1), Vec::new());
    let h = &card.holds[0];
    assert!(h.strategy.is_none() && h.phase.is_none());
    assert!(h.unreadable.is_some());
}

/// The main agent acts as the role of the credential minting its tickets; a subagent as its type's
/// mapped role, its type read from a live ticket else from its own records; an unmapped or untyped
/// one holds no role.
#[test]
fn agents_carry_the_role_the_facts_that_enforce_it_give() {
    let db = db();
    let a = new_task(&db, "task:a", "Implement");
    let b = new_task(&db, "task:b", "Review");
    let grant = db
        .write_txn("test", |c, m| roles::rotate_container(c, m))
        .unwrap()
        .0;
    with(&db, move |c, m| {
        registry(c, S1, T0);
        roles::map_agent_type(c, m, "implementer", Some(Role::Implementer)).unwrap();
        bind(c, S1, "agent-x", a);
        bind(c, S1, "agent-y", b);
        // agent-x's type is in its own workflow move.
        c.execute(
            &format!(
                "INSERT INTO workflow_transitions (txn_id, item_id, at, event, from_phase, to_phase,
                                                   role, actor)
                 VALUES ('t', ?2, {ISO}, 'submit', 'implement', 'review', 'implementer',
                         'implementer@agent-x')"
            ),
            params![T0 + 2 * MIN, a.get()],
        )
        .unwrap();
    });
    let card = one(&db, hint(S1), Vec::new());
    let main = &card.agents[0];
    assert_eq!(main.agent_id, None);
    assert_eq!(
        (main.role.as_deref(), main.role_from.as_str(), main.grant),
        (Some("coordinator"), "container_default", Some(grant.id)),
        "no live ticket: the container's credential, assumed"
    );
    let x = &card.agents[1];
    assert_eq!(x.agent_id.as_deref(), Some("agent-x"));
    assert_eq!(x.agent_type.as_deref(), Some("implementer"));
    assert_eq!(
        (x.role.as_deref(), x.role_from.as_str()),
        (Some("implementer"), "agent_type")
    );
    assert_eq!(x.task.as_deref(), Some("task:a"));
    assert_eq!(x.task_title.as_deref(), Some("Implement"));
    assert_eq!(x.last_event_ms, Some(T0 + 2 * MIN));
    assert!(!x.live);
    let y = &card.agents[2];
    assert_eq!(
        (
            y.agent_type.as_deref(),
            y.role.as_deref(),
            y.role_from.as_str()
        ),
        (None, None, "none"),
        "an untyped subagent holds no role"
    );

    // A live ticket names agent-y's type (unmapped: still no role) and marks it in a call; a
    // ticket's type is never an operator's role.
    let live = vec![LiveAgent {
        session: S1.into(),
        agent_id: Some("agent-y".into()),
        agent_type: Some("reviewer".into()),
        minted_by: grant.id,
    }];
    let card = one(&db, hint(S1), live);
    let y = &card.agents[2];
    assert_eq!(y.agent_type.as_deref(), Some("reviewer"));
    assert_eq!(y.role, None, "reviewer is not mapped");
    assert!(y.live);
}

/// A session started with a role token acts as that token's role while a ticket it minted is live —
/// observed. Idle, no ticket names the minter, so the main agent is reported as the container's
/// credential, marked assumed (`container_default`), never as observed (`credential`).
#[test]
fn an_idle_role_token_session_is_reported_as_assumed_not_observed() {
    let db = db();
    let container = db
        .write_txn("test", |c, m| roles::rotate_container(c, m))
        .unwrap()
        .0;
    let token = db
        .write_txn("test", |c, m| {
            roles::mint(c, m, roles::Minter::Operator, Role::Implementer, "op", None)
        })
        .unwrap()
        .0;
    with(&db, |c, _| registry(c, S1, T0));

    let live = vec![LiveAgent {
        session: S1.into(),
        agent_id: None,
        agent_type: None,
        minted_by: token.id,
    }];
    let main = one(&db, hint(S1), live).agents.remove(0);
    assert_eq!(
        (main.role.as_deref(), main.role_from.as_str(), main.grant),
        (Some("implementer"), "credential", Some(token.id)),
        "a live ticket's minter is observed"
    );
    assert!(main.live);

    let main = one(&db, hint(S1), Vec::new()).agents.remove(0);
    assert_eq!(
        (main.role.as_deref(), main.role_from.as_str(), main.grant),
        (Some("coordinator"), "container_default", Some(container.id)),
        "idle: the container's role, marked assumed — never `credential`"
    );
    assert!(!main.live);
}

/// The branch is only ever the caller's reading: a coordinator's tasks land one after another, so
/// "the one branch its tasks record" flipped as they did. The repo is the one value the claimed
/// tasks record — never one picked from several. Each hold carries its own branch.
#[test]
fn the_branch_is_only_the_callers_reading_and_each_hold_carries_its_own() {
    let db = db();
    let a = new_task(&db, "task:a", "A");
    let b = new_task(&db, "task:b", "B");
    with(&db, move |c, m| {
        claim(c, a, S1, T0);
        set_facet(c, m, a, FACET_BRANCH, "feat/a").unwrap();
        set_facet(c, m, a, FACET_REPO, "jkb").unwrap();
    });
    let card = one(&db, hint(S1), Vec::new());
    assert_eq!(card.branch, None, "one task's branch is not the session's");
    assert_eq!(card.repo.as_deref(), Some("jkb"));
    assert_eq!(card.holds[0].branch.as_deref(), Some("feat/a"));
    with(&db, move |c, m| {
        claim(c, b, S1, T0);
        set_facet(c, m, b, FACET_BRANCH, "feat/b").unwrap();
    });
    let card = one(&db, hint(S1), Vec::new());
    assert_eq!(card.branch, None);
    assert_eq!(card.repo.as_deref(), Some("jkb"));
    let branches: Vec<Option<&str>> = card.holds.iter().map(|h| h.branch.as_deref()).collect();
    assert_eq!(branches, [Some("feat/a"), Some("feat/b")]);
    let card = one(
        &db,
        SessionHint {
            session: S1.into(),
            branch: Some("feat/read".into()),
            repo: None,
        },
        Vec::new(),
    );
    assert_eq!(
        card.branch.as_deref(),
        Some("feat/read"),
        "the caller's reading is the branch"
    );
}

/// A hold says where its work lands, its swarm group, its newest pull request, what it waits on
/// (only what is not yet settled) and how many review rounds it has had: what the Work view draws.
#[test]
fn a_hold_carries_its_landing_group_pr_and_what_it_waits_on() {
    use crate::lifecycle::TaskFacts;
    use crate::transition::{self, Labels};
    let db = db();
    let a = new_task(&db, "task:a", "A");
    let _dep = new_task(&db, "task:dep", "The dependency");
    let done = new_task(&db, "task:done", "Done already");
    with(&db, move |c, m| {
        claim(c, a, S1, T0);
        set_facet(c, m, a, super::FACET_SWARM_LEAD, "task:lead").unwrap();
        crate::task::add_dependency(c, m, a, "task:dep").unwrap();
        crate::task::add_dependency(c, m, a, "task:done").unwrap();
        crate::task::set_status(c, m, done, jkb_types::TaskStatus::Done).unwrap();
        let facts = TaskFacts::default();
        transition::note(
            c,
            m,
            a,
            &facts,
            &Labels {
                branch: Some("swarm-task/a".into()),
                onto: Some("fleet/x".into()),
                ..Labels::default()
            },
        )
        .unwrap();
        transition::note(
            c,
            m,
            a,
            &facts,
            &Labels {
                pr_number: Some(83),
                ..Labels::default()
            },
        )
        .unwrap();
    });
    let h = one(&db, hint(S1), Vec::new()).holds.remove(0);
    assert_eq!(h.onto.as_deref(), Some("fleet/x"));
    assert_eq!(h.lead.as_deref(), Some("task:lead"));
    assert_eq!(h.pr, Some(83));
    let waits: Vec<(&str, &str)> = h
        .waits_on
        .iter()
        .map(|t| (t.uid.as_str(), t.title.as_str()))
        .collect();
    assert_eq!(
        waits,
        [("task:dep", "The dependency")],
        "a settled dependency is not waited on"
    );
    assert!(h.waits_since_ms.is_some(), "when its edge was made");
    assert_eq!(h.review_rounds, 0);
    // Older clients read none of it: each field is left out when it says nothing.
    let json = serde_json::to_value(one(&db, hint(S1), Vec::new()).holds.remove(0)).unwrap();
    assert!(json.get("branch").is_none() && json.get("review_rounds").is_none());
    assert!(json.get("blocks").is_none() && json.get("lag").is_none());

    // Each recorded review round counts; the same round recorded twice is one.
    for (ns, sha) in [
        ("reviews/r1", "abc"),
        ("reviews/r2", "def"),
        ("reviews/r2", "def"),
    ] {
        with(&db, move |c, m| {
            crate::reviews::record(
                c,
                m,
                a,
                ns,
                sha,
                "test",
                crate::reviews::RoundSource::AnyNamespace,
            )
            .unwrap();
        });
    }
    let h = one(&db, hint(S1), Vec::new()).holds.remove(0);
    assert_eq!(h.review_rounds, 2);
    let json = serde_json::to_value(&h).unwrap();
    assert_eq!(
        json["review_rounds"], 2,
        "a count is carried once it says something"
    );
}

/// A hold lists what it holds up: the open tasks, in any session, whose `depends_on` edge to it is
/// unsettled. A finished dependent is not held up, and a settled task holds up nothing.
#[test]
fn a_hold_lists_the_open_tasks_it_holds_up() {
    let db = db();
    let a = new_task(&db, "task:a", "A");
    let settled = new_task(&db, "task:settled", "Settled");
    let other = new_task(&db, "task:other", "Another session's");
    let finished = new_task(&db, "task:finished", "Finished dependent");
    let late = new_task(&db, "task:late", "Waits on the settled one");
    with(&db, move |c, m| {
        claim(c, a, S1, T0);
        // A done task's claim is released: a binding keeps it on the card.
        bind(c, S1, "sub-1", settled);
        claim(c, other, S2, T0);
        crate::task::add_dependency(c, m, other, "task:a").unwrap();
        crate::task::add_dependency(c, m, finished, "task:a").unwrap();
        crate::task::add_dependency(c, m, late, "task:settled").unwrap();
        crate::task::set_status(c, m, finished, jkb_types::TaskStatus::Done).unwrap();
        crate::task::set_status(c, m, settled, jkb_types::TaskStatus::Done).unwrap();
    });
    let _ = (finished, late);
    let card = one(&db, hint(S1), Vec::new());
    let of = |uid: &str| card.holds.iter().find(|h| h.uid == uid).unwrap().clone();
    let blocks: Vec<(String, String)> = of("task:a")
        .blocks
        .iter()
        .map(|t| (t.uid.clone(), t.title.clone()))
        .collect();
    assert_eq!(
        blocks,
        [("task:other".to_owned(), "Another session's".to_owned())],
        "an open dependent of another session, never a finished one"
    );
    assert!(
        of("task:settled").blocks.is_empty(),
        "a settled task holds nothing up"
    );
}

/// `task`'s design submitted by a designer: it moves to `design_review`.
fn submit_design(c: &Connection, m: &crate::WriteMeta, task: ItemId) {
    let designer = crate::workflow::store::Actor {
        roles: vec![Role::Designer],
        principal: "d@1".to_owned(),
        session: None,
    };
    crate::workflow::store::fire(
        c,
        m,
        task,
        crate::workflow::WorkflowEvent::SubmitDesign,
        &designer,
        None,
        None,
        Some(&[]),
    )
    .unwrap();
}

/// A hold says when it entered its current workflow phase, which a status-only move leaves alone; a
/// hold whose status was moved past its phase by hand carries the lag, and its step's start is that
/// status move. The measured sequence: start, a note, then an override to `needs_review` with no
/// workflow event.
#[test]
fn a_hold_says_when_it_entered_its_phase_and_when_its_record_lags() {
    use crate::workflow::store::{fire, history, Actor};
    use crate::workflow::WorkflowEvent;
    let db = db();
    let a = new_task(&db, "task:a", "Designed");
    let b = new_task(&db, "task:b", "Overridden");
    let d = new_task(&db, "task:d", "Done by hand");
    with(&db, move |c, m| {
        registry(c, S1, T0);
        for id in [a, b] {
            claim(c, id, S1, T0);
        }
        // A done task's claim is released: a binding keeps it on the card.
        bind(c, S1, "sub-1", d);
        submit_design(c, m, a);
        // A status-only move after it.
        crate::task::set_status(c, m, a, jkb_types::TaskStatus::InProgress).unwrap();
        // b: start, note, override to needs_review, the workflow still in design.
        crate::task::set_status(c, m, b, jkb_types::TaskStatus::InProgress).unwrap();
        crate::transition::note(
            c,
            m,
            b,
            &crate::lifecycle::TaskFacts::default(),
            &crate::transition::Labels::default(),
        )
        .unwrap();
        crate::task::set_status(c, m, b, jkb_types::TaskStatus::NeedsReview).unwrap();
        // d: designed and approved (implement), then done by hand.
        submit_design(c, m, d);
        fire(
            c,
            m,
            d,
            WorkflowEvent::ApproveDesign,
            &Actor::operator(),
            None,
            None,
            None,
        )
        .unwrap();
        crate::task::set_status(c, m, d, jkb_types::TaskStatus::Done).unwrap();
    });
    let (submitted, b_moved, d_moved) = db
        .read(move |c| {
            let at = |r: &crate::workflow::store::WorkflowRow| {
                crate::trace::spool::iso_ms(&r.at).unwrap()
            };
            let newest_status = |id| super::status_moved(c, id).map(|t| t.unwrap());
            // The move into design_review, not the history's first row: `fire` pins the strategy
            // first, in a row of its own (design to design) that can be a millisecond earlier.
            let into_review = history(c, a)?
                .into_iter()
                .find(|r| {
                    r.to_phase == "design_review"
                        && r.from_phase.as_deref() != Some("design_review")
                })
                .unwrap();
            Ok((at(&into_review), newest_status(b)?, newest_status(d)?))
        })
        .unwrap();
    let card = one(&db, hint(S1), Vec::new());
    let of = |uid: &str| card.holds.iter().find(|h| h.uid == uid).unwrap().clone();
    let ha = of("task:a");
    assert_eq!(ha.phase.as_deref(), Some("design_review"));
    assert_eq!(ha.status.as_deref(), Some("in_progress"));
    assert_eq!(
        ha.phase_since_ms,
        Some(submitted),
        "the workflow move, not the status move"
    );
    assert_eq!(ha.lag, None, "status and phase agree");

    let hb = of("task:b");
    assert_eq!(hb.phase.as_deref(), Some("design"));
    assert_eq!(
        hb.lag,
        Some(super::RecordLag {
            status: "needs_review".into(),
            implied: "review".into(),
        })
    );
    assert_eq!(
        hb.phase_since_ms,
        Some(b_moved),
        "a lagged hold's step starts at its status move"
    );

    let hd = of("task:d");
    assert_eq!(hd.phase.as_deref(), Some("implement"));
    assert_eq!(hd.lag.as_ref().map(|l| l.implied.as_str()), Some("landed"));
    assert_eq!(hd.phase_since_ms, Some(d_moved));

    // An older client reads none of it, and a hold from an older daemon decodes without it.
    let json = serde_json::to_value(&ha).unwrap();
    assert!(json.get("lag").is_none() && json.get("blocks").is_none());
    let mut old = serde_json::to_value(&hb).unwrap();
    for k in ["lag", "blocks", "phase_since_ms"] {
        old.as_object_mut().unwrap().remove(k);
    }
    let back: super::Hold = serde_json::from_value(old).unwrap();
    assert_eq!(
        (back.lag, back.phase_since_ms, back.blocks.len()),
        (None, None, 0)
    );
}

/// The lag rule, every pairing: only a status past what the phase allows lags.
#[test]
fn the_record_lag_rule() {
    use super::record_lag;
    for phase in ["design", "design_review", "implement"] {
        assert_eq!(
            record_lag(Some("needs_review"), Some(phase)).map(|l| l.implied),
            Some("review".to_owned()),
            "{phase}"
        );
    }
    for phase in ["review", "systemic_review", "landable", "landed"] {
        assert_eq!(
            record_lag(Some("needs_review"), Some(phase)),
            None,
            "{phase}"
        );
    }
    for phase in ["design", "implement", "review", "landable"] {
        assert_eq!(
            record_lag(Some("done"), Some(phase)).map(|l| l.implied),
            Some("landed".to_owned()),
            "{phase}"
        );
    }
    assert_eq!(record_lag(Some("done"), Some("landed")), None);
    assert_eq!(record_lag(Some("in_progress"), Some("design")), None);
    assert_eq!(record_lag(Some("done"), None), None, "an unreadable phase");
    assert_eq!(record_lag(None, Some("design")), None);
}

/// No sessions named: every live session the registry holds. A malformed id, or too many, is
/// refused.
#[test]
fn every_live_session_when_none_is_named_and_bad_asks_are_refused() {
    let db = db();
    with(&db, |c, _| {
        registry(c, S2, T0);
        registry(c, S1, T0);
    });
    let all = db.read(|c| summaries(c, &[], &[], T0)).unwrap();
    let ids: Vec<&str> = all.iter().map(|c| c.summary.session.as_str()).collect();
    assert_eq!(ids, [S1, S2]);
    assert!(db
        .read(|c| summaries(c, &[hint("not a session")], &[], T0))
        .is_err());
    let many: Vec<SessionHint> = (0..=MAX_SUMMARY_SESSIONS).map(|_| hint(S1)).collect();
    assert!(db.read(move |c| summaries(c, &many, &[], T0)).is_err());
}

fn prompt(c: &Connection, m: &crate::WriteMeta, session: &str, launch: Launch, title: &str) {
    let d = design::create(
        c,
        m,
        "jkb",
        "The parser",
        "Some text.",
        &crate::design::Author::operator(),
    )
    .unwrap();
    prompts::record(
        c,
        m,
        &prompts::RecordPrompt {
            design: d.uid,
            session: session.to_owned(),
            cwd: "/w".to_owned(),
            launch,
            subject: None,
            quote: None,
            title: title.to_owned(),
        },
    )
    .unwrap();
}

fn rename(db: &Db, session: &'static str, name: &'static str) {
    with(db, move |c, m| {
        names::rename(c, m, session, name, T0).unwrap();
    });
}

fn observe(
    db: &Db,
    session: &'static str,
    first: Option<&'static str>,
    title: Option<&'static str>,
) {
    with(db, move |c, m| {
        names::observe(c, m, session, first, title, T0).unwrap();
    });
}

/// The whole ladder, rung by rung from the top: each rung names the session over every rung below it,
/// and removing it hands the name to the next. The operator's name, a claimed task, a *Discuss*,
/// Claude's title, the first message, the branch, the repo and start time.
#[test]
fn each_rung_of_the_ladder_wins_over_the_ones_below_it() {
    let db = db();
    let a = new_task(&db, "task:a", "Write the parser");
    with(&db, move |c, m| {
        registry(c, S1, T0);
        claim(c, a, S1, T0);
        prompt(c, m, S1, Launch::Discuss, "The parser");
    });
    observe(
        &db,
        S1,
        Some("please fix the lexer\nand then the parser"),
        Some("Fix the lexer"),
    );
    rename(&db, S1, "  My parser session \n");
    let named = |db: &Db, branch: Option<&str>| {
        one(
            db,
            SessionHint {
                session: S1.into(),
                branch: branch.map(str::to_owned),
                repo: Some("jkb".into()),
            },
            Vec::new(),
        )
        .name
    };

    assert_eq!(
        named(&db, Some("feat/x")),
        SessionName::Operator {
            name: "My parser session".into()
        },
        "the operator's name wins over everything"
    );
    rename(&db, S1, "   ");
    assert!(
        matches!(named(&db, Some("feat/x")), SessionName::Task { ref title, .. } if title == "Write the parser"),
        "an empty name clears it; the claimed task is next"
    );
    with(&db, |c, _| {
        c.execute("UPDATE items SET claimant_id = NULL, claimed_at = NULL", [])
            .unwrap();
    });
    assert!(
        matches!(named(&db, Some("feat/x")), SessionName::Prompt { ref launch, .. } if launch == "discuss"),
        "then the Discuss prompt"
    );
    with(&db, |c, _| {
        c.execute("DELETE FROM items WHERE kind = 'design_prompt'", [])
            .unwrap();
    });
    assert_eq!(
        named(&db, Some("feat/x")),
        SessionName::ClaudeTitle {
            title: "Fix the lexer".into()
        },
        "then Claude's own title"
    );
    with(&db, |c, _| {
        c.execute("UPDATE claude_session_names SET claude_title = NULL", [])
            .unwrap();
    });
    let first = named(&db, Some("feat/x"));
    assert_eq!(
        first,
        SessionName::FirstMessage {
            text: "please fix the lexer".into()
        },
        "then the first line of the first message"
    );
    assert_eq!(first.label(|_| String::new()), "please fix the lexer");
    with(&db, |c, _| {
        c.execute("DELETE FROM claude_session_names", []).unwrap();
    });
    assert_eq!(
        named(&db, Some("feat/x")),
        SessionName::Branch {
            branch: "feat/x".into()
        },
        "then the branch"
    );
    assert_eq!(
        named(&db, None),
        SessionName::Started {
            repo: Some("jkb".into()),
            started_at_ms: Some(T0)
        },
        "then the repo and start time"
    );
}

/// A *New prompt* launch's recorded title is the button's own word ("New: New", operator feedback):
/// never a name. The rung below names the session; a *Discuss* still does.
#[test]
fn a_new_prompt_launch_title_is_never_a_name() {
    let db = db();
    with(&db, |c, m| {
        registry(c, S1, T0);
        prompt(c, m, S1, Launch::New, "New");
        registry(c, S2, T0);
        prompt(c, m, S2, Launch::Discuss, "The parser");
    });
    assert_eq!(
        one(&db, hint(S1), Vec::new()).name,
        SessionName::Started {
            repo: None,
            started_at_ms: Some(T0)
        }
    );
    observe(&db, S1, Some("tidy the docs"), None);
    let card = one(&db, hint(S1), Vec::new());
    assert_eq!(
        card.name,
        SessionName::FirstMessage {
            text: "tidy the docs".into()
        }
    );
    assert_eq!(
        one(&db, hint(S2), Vec::new()).name.label(|_| String::new()),
        "Discuss: The parser"
    );
}

/// The new rungs travel as their own `rung`, with only their own field, so an older app reads an
/// unknown rung (it shows the directory) rather than a malformed name.
#[test]
fn the_new_rungs_are_tagged_and_carry_one_field() {
    for (name, rung, field) in [
        (
            SessionName::Operator { name: "x".into() },
            "operator",
            "name",
        ),
        (
            SessionName::ClaudeTitle { title: "x".into() },
            "claude_title",
            "title",
        ),
        (
            SessionName::FirstMessage { text: "x".into() },
            "first_message",
            "text",
        ),
    ] {
        let v = serde_json::to_value(&name).unwrap();
        assert_eq!(v, serde_json::json!({ "rung": rung, field: "x" }));
        assert_eq!(serde_json::from_value::<SessionName>(v).unwrap(), name);
    }
}

/// A notification is subtitled with the ladder's name; a session named only by its start time keeps
/// the directory's, since the daemon cannot spell a time in the reader's zone.
#[test]
fn a_notification_is_named_by_the_same_ladder() {
    let db = db();
    with(&db, |c, _| registry(c, S1, T0));
    assert_eq!(db.read(|c| name_for_notification(c, S1, T0)).unwrap(), None);
    rename(&db, S1, "Parser work");
    assert_eq!(
        db.read(|c| name_for_notification(c, S1, T0)).unwrap(),
        Some("Parser work".to_owned())
    );
    assert_eq!(
        db.read(|c| name_for_notification(c, "not a session", T0))
            .unwrap(),
        None
    );
}

/// A subagent runs until its `SubagentStop` is recorded, or until its session ends; nothing else
/// records an end (the reading of one unheard for half an hour is
/// `a_subagent_unheard_for_the_quiet_bound_is_not_drawn_running`). Operator report 2026-12-12: "40
/// agents" counted every subagent a session had ever started.
#[test]
fn a_subagent_has_ended_at_its_stop_or_its_sessions_end_and_no_sooner() {
    let db = db();
    let a = new_task(&db, "task:a", "Implement");
    let b = new_task(&db, "task:b", "Review");
    with(&db, move |c, _| {
        registry(c, S1, T0);
        bind(c, S1, "agent-x", a);
        bind(c, S1, "agent-y", b);
    });
    let ended = |card: SessionCard| -> Vec<(Option<String>, Option<i64>)> {
        card.agents
            .into_iter()
            .map(|g| (g.agent_id, g.ended_ms))
            .collect()
    };
    let x = || Some("agent-x".to_owned());
    let y = || Some("agent-y".to_owned());
    assert_eq!(
        ended(one(&db, hint(S1), Vec::new())),
        vec![(None, None), (x(), None), (y(), None)],
        "a live session's agents run, however quiet"
    );

    // agent-x stops, and stops again later: the latest end wins.
    with(&db, move |c, m| {
        crate::claude_session::subagent_ended(c, m, S1, "agent-x", T0 + 3 * MIN).unwrap();
        crate::claude_session::subagent_ended(c, m, S1, "agent-x", T0 + 5 * MIN).unwrap();
    });
    assert_eq!(
        ended(one(&db, hint(S1), Vec::new())),
        vec![(None, None), (x(), Some(T0 + 5 * MIN)), (y(), None)]
    );
    let from = |card: SessionCard| -> Vec<Option<EndedFrom>> {
        card.agents.into_iter().map(|g| g.ended_from).collect()
    };
    assert_eq!(
        from(one(&db, hint(S1), Vec::new())),
        vec![None, Some(EndedFrom::Recorded), None],
        "an end says where it comes from exactly when there is one"
    );

    // The session ends: agent-y, whose stop was never heard, has ended with it; agent-x keeps its own.
    with(&db, move |c, _| {
        c.execute(
            "UPDATE claude_sessions SET ended_at = ?1, end_reason = 'exit' WHERE session = ?2",
            params![T0 + 8 * MIN, S1],
        )
        .unwrap();
    });
    assert_eq!(
        ended(one(&db, hint(S1), Vec::new())),
        vec![
            (None, Some(T0 + 8 * MIN)),
            (x(), Some(T0 + 5 * MIN)),
            (y(), Some(T0 + 8 * MIN))
        ]
    );
    assert_eq!(
        from(one(&db, hint(S1), Vec::new())),
        vec![
            Some(EndedFrom::Session),
            Some(EndedFrom::Recorded),
            Some(EndedFrom::Session)
        ],
        "the main agent's end and agent-y's are the session's; agent-x's is its own stop"
    );
}

/// A subagent with no recorded end that jkb has not heard from for [`SUBAGENT_QUIET_AFTER_MS`] — its
/// stop lost, or its parent's `TaskStop` killed it — reads as ended where it was last heard, so the
/// session card does not draw it as running for ever (measured 2026-12-22: five of the seven agents
/// one session drew as running had been gone 90 minutes to two days). Every tool call's hook event
/// keeps a working one heard; a live ticket keeps it running however quiet; its next hook event reads
/// it running again; and a recorded end still wins.
#[test]
fn a_subagent_unheard_for_the_quiet_bound_is_not_drawn_running() {
    use crate::claude_session::{subagent_active, subagent_activity_due, subagent_ended};
    use crate::timeline::SUBAGENT_QUIET_AFTER_MS as QUIET;
    let db = db();
    with(&db, move |c, m| {
        registry(c, S1, T0);
        subagent_active(c, m, S1, "agent-x", Some("implementer"), T0).unwrap();
        subagent_active(c, m, S1, "agent-y", Some("reviewer"), T0).unwrap();
    });
    let at = |db: &Db, now: i64, live: Vec<LiveAgent>| -> Vec<(Option<String>, Option<i64>)> {
        db.read(move |c| summaries(c, &[hint(S1)], &live, now))
            .unwrap()
            .remove(0)
            .agents
            .into_iter()
            .map(|g| (g.agent_id, g.ended_ms))
            .collect()
    };
    let x = || Some("agent-x".to_owned());
    let y = || Some("agent-y".to_owned());

    // agent-x works on: a tool call every few minutes, each heard (one write a minute at most).
    for k in 1..=12 {
        let now = T0 + k * 4 * MIN;
        assert!(
            db.read(move |c| subagent_activity_due(c, S1, "agent-x", None, now))
                .unwrap(),
            "four minutes since it was last heard: due"
        );
        with(&db, move |c, m| {
            subagent_active(c, m, S1, "agent-x", None, now).unwrap();
        });
        assert!(
            !db.read(move |c| subagent_activity_due(c, S1, "agent-x", None, now + 1_000))
                .unwrap(),
            "heard a second ago: no write"
        );
    }
    let act = db
        .read(|c| crate::claude_session::subagent_activity(c, S1))
        .unwrap();
    assert_eq!(
        (act["agent-x"].last_active, act["agent-x"].last_seen),
        (T0, T0 + 48 * MIN),
        "heard moves; the activity that ends and reopens it does not"
    );

    let now = T0 + 48 * MIN + 10 * MIN;
    assert_eq!(
        at(&db, now, Vec::new()),
        vec![(None, None), (x(), None), (y(), Some(T0))],
        "agent-x was heard ten minutes ago and runs; agent-y, unheard for 58, reads ended at its start"
    );
    let from = |db: &Db, now: i64| -> Vec<Option<EndedFrom>> {
        db.read(move |c| summaries(c, &[hint(S1)], &[], now))
            .unwrap()
            .remove(0)
            .agents
            .into_iter()
            .map(|g| g.ended_from)
            .collect()
    };
    assert_eq!(
        from(&db, now),
        vec![None, None, Some(EndedFrom::Quiet)],
        "agent-y's end is the quiet-bound reading, not a recorded one"
    );
    assert_eq!(
        at(&db, T0 + QUIET, Vec::new())[2],
        (y(), None),
        "at the bound itself it still runs"
    );
    let in_call = vec![LiveAgent {
        session: S1.into(),
        agent_id: Some("agent-y".into()),
        agent_type: None,
        minted_by: 0,
    }];
    assert_eq!(
        at(&db, now, in_call)[2],
        (y(), None),
        "in a tool call now: running however quiet"
    );

    // agent-y is heard again: it reads running again. Nothing was recorded, only read.
    with(&db, move |c, m| {
        subagent_active(c, m, S1, "agent-y", None, now).unwrap();
    });
    assert!(db
        .read(|c| crate::claude_session::subagent_ends(c, S1))
        .unwrap()
        .is_empty());
    assert_eq!(at(&db, now + MIN, Vec::new())[2], (y(), None));

    // A recorded end wins over the quiet reading, however long ago it was heard.
    with(&db, move |c, m| {
        subagent_ended(c, m, S1, "agent-x", T0 + 49 * MIN).unwrap();
    });
    assert_eq!(
        at(&db, now + 5 * QUIET, Vec::new()),
        vec![(None, None), (x(), Some(T0 + 49 * MIN)), (y(), Some(now))]
    );
    assert_eq!(
        from(&db, now + 5 * QUIET),
        vec![None, Some(EndedFrom::Recorded), Some(EndedFrom::Quiet)]
    );
}

/// `--json` carries where an end comes from in the form `EndedFrom::as_str` names, and an
/// older jkb's card, which has no `ended_from`, reads as `None`.
#[test]
fn an_ends_origin_serializes_as_its_name() {
    for from in [EndedFrom::Recorded, EndedFrom::Session, EndedFrom::Quiet] {
        assert_eq!(
            serde_json::to_value(from).unwrap(),
            serde_json::Value::String(from.as_str().to_owned())
        );
    }
    let older = serde_json::json!({
        "agent_id": "a1", "agent_type": null, "role": null, "role_from": "none", "grant": null,
        "task": null, "task_title": null, "live": false, "last_event_ms": null, "ended_ms": 5,
    });
    let a: AgentFacts = serde_json::from_value(older).unwrap();
    assert_eq!((a.ended_ms, a.ended_from), (Some(5), None));
}

/// A stop is refused for a malformed session or an empty agent id, and pruned with its session.
#[test]
fn a_subagent_end_is_checked_and_goes_with_its_session() {
    let db = db();
    let bad = db.write_txn("test", |c, m| {
        crate::claude_session::subagent_ended(c, m, "not a session", "agent-x", T0)
    });
    assert!(bad.is_err(), "{bad:?}");
    let empty = db.write_txn("test", |c, m| {
        crate::claude_session::subagent_ended(c, m, S1, "", T0)
    });
    assert!(empty.is_err(), "{empty:?}");

    with(&db, |c, m| {
        registry(c, S1, T0);
        crate::claude_session::subagent_ended(c, m, S1, "agent-x", T0).unwrap();
    });
    // A start long after S1 was last seen prunes S1, and its subagent's end with it.
    with(&db, |c, m| {
        let p = crate::claude_session::Process {
            session: S2,
            pid: "8",
            instance: "h",
        };
        crate::claude_session::started_with_inbox(
            c,
            m,
            &p,
            "/w",
            "startup",
            None,
            T0 + 400 * 24 * 60 * MIN,
        )
        .unwrap();
    });
    let left = db
        .read(|c| crate::claude_session::subagent_ends(c, S1))
        .unwrap();
    assert!(left.is_empty(), "{left:?}");
}

/// A process's end records an end for every subagent of its session that has none, and nothing takes
/// it back: neither a resume by a new process nor the same process reviving its row (review rounds 1
/// and 2: every subagent whose stop was never recorded read as running again after a resume).
#[test]
fn a_process_end_ends_its_sessions_subagents_and_no_resume_revives_them() {
    use crate::claude_session::{ended, gone, started_with_inbox, subagent_ends, Process};
    let p7 = Process {
        session: S1,
        pid: "7",
        instance: "h",
    };
    let p8 = Process {
        session: S1,
        pid: "8",
        instance: "h",
    };
    let db = db();
    let a = new_task(&db, "task:a", "Before");
    let b = new_task(&db, "task:b", "After");
    let ended_ms = |db: &Db| -> Vec<(Option<String>, Option<i64>)> {
        one(db, hint(S1), Vec::new())
            .agents
            .into_iter()
            .map(|g| (g.agent_id, g.ended_ms))
            .collect()
    };
    let x = || Some("before".to_owned());
    let y = || Some("after".to_owned());

    with(&db, move |c, m| {
        started_with_inbox(c, m, &p7, "/w", "startup", None, T0).unwrap();
        bind(c, S1, "before", a);
        // The process ends (`/clear`, or `/resume` elsewhere): "before", whose stop was never heard,
        // ends with it.
        ended(c, m, &p7, "clear", T0 + 3 * MIN).unwrap();
        // The same process resumes the session: its row is revived and its end cleared.
        started_with_inbox(c, m, &p7, "/w", "resume", None, T0 + 4 * MIN).unwrap();
        bind(c, S1, "after", b);
    });
    assert_eq!(
        ended_ms(&db),
        vec![(None, None), (y(), None), (x(), Some(T0 + 3 * MIN))],
        "the revived process runs \"after\"; \"before\" keeps the end it was given"
    );

    // A second process holds it too and is proved gone while the first still lives: nothing ends, since
    // jkb cannot tell which ran "after" (review round 3: a crashed process's row, ended late by the
    // sweep, ended the resumed process's running subagents).
    with(&db, move |c, m| {
        started_with_inbox(c, m, &p8, "/w", "resume", None, T0 + 5 * MIN).unwrap();
        assert!(gone(c, m, &p8, T0 + 6 * MIN).unwrap());
    });
    let ends = db.read(|c| subagent_ends(c, S1)).unwrap();
    assert_eq!(
        (ends.get("before").copied(), ends.get("after").copied()),
        (Some(T0 + 3 * MIN), None)
    );
    // The last one ends: "after" ends with it; "before" keeps its first end.
    with(&db, move |c, m| {
        ended(c, m, &p7, "exit", T0 + 7 * MIN).unwrap();
    });
    let ends = db.read(|c| subagent_ends(c, S1)).unwrap();
    assert_eq!(
        (ends.get("before").copied(), ends.get("after").copied()),
        (Some(T0 + 3 * MIN), Some(T0 + 7 * MIN))
    );

    // A pid-less row's end proves nothing about which process ran what: it records nothing.
    let db2 = Db::open_in_memory().unwrap();
    let c2 = new_task(&db2, "task:c", "Pidless");
    with(&db2, move |c, m| {
        let blind = Process {
            session: S2,
            pid: "",
            instance: "h",
        };
        started_with_inbox(c, m, &blind, "/w", "startup", None, T0).unwrap();
        bind(c, S2, "z", c2);
        ended(c, m, &blind, "exit", T0 + MIN).unwrap();
    });
    assert!(db2.read(|c| subagent_ends(c, S2)).unwrap().is_empty());
}

/// A live pid-less row holds the session as a named one does (review round 5): a named process's end
/// writes nothing while it lives, since a process the hook could not name may still run the subagent.
/// That row's own end records nothing either, and a session with a pid-less row never reads ended, so
/// the subagent reads running until its own stop: the cost `end_open_subagents` names.
#[test]
fn a_live_pid_less_row_keeps_a_named_ends_sweep_from_ending_subagents() {
    use crate::claude_session::{ended, started_with_inbox, subagent_ends, Process};
    let named = Process {
        session: S1,
        pid: "7",
        instance: "h",
    };
    let blind = Process {
        session: S1,
        pid: "",
        instance: "h",
    };
    let db = db();
    let a = new_task(&db, "task:a", "Review");
    with(&db, move |c, m| {
        started_with_inbox(c, m, &named, "/w", "startup", None, T0).unwrap();
        started_with_inbox(c, m, &blind, "/w", "startup", None, T0 + MIN).unwrap();
        bind(c, S1, "rev", a);
        ended(c, m, &named, "exit", T0 + 2 * MIN).unwrap();
    });
    assert!(
        db.read(|c| subagent_ends(c, S1)).unwrap().is_empty(),
        "the pid-less process may still run \"rev\""
    );
    assert_eq!(
        db.read(|c| crate::claude_session::state(c, S1)).unwrap(),
        crate::claude_session::SessionState::Live
    );
    assert_eq!(
        one(&db, hint(S1), Vec::new()).agents[1].ended_ms,
        None,
        "\"rev\" reads running"
    );

    with(&db, move |c, m| {
        ended(c, m, &blind, "exit", T0 + 3 * MIN).unwrap();
    });
    assert!(
        db.read(|c| subagent_ends(c, S1)).unwrap().is_empty(),
        "a pid-less end records nothing"
    );
    assert_eq!(
        db.read(|c| crate::claude_session::state(c, S1)).unwrap(),
        crate::claude_session::SessionState::Unknown
    );
    assert_eq!(
        one(&db, hint(S1), Vec::new()).agents[1].ended_ms,
        None,
        "only its own stop ends \"rev\" now"
    );
    with(&db, move |c, m| {
        crate::claude_session::subagent_ended(c, m, S1, "rev", T0 + 4 * MIN).unwrap();
    });
    assert_eq!(
        one(&db, hint(S1), Vec::new()).agents[1].ended_ms,
        Some(T0 + 4 * MIN)
    );
}

/// Review round 3's scenario: a process killed with the container leaves its row live; the session is
/// resumed in a new process, which starts subagents; a later sweep proves the dead row gone. That end
/// must not end the new process's subagents. The resumed process's own end does, and a subagent known
/// only by the run request it filed ends with it too. A `gone` on a row already ended writes nothing.
#[test]
fn a_late_sweep_of_a_dead_process_ends_no_subagent_of_the_live_one() {
    use crate::claude_session::{ended, gone, started_with_inbox, subagent_ends, Process};
    use crate::exec::{self, Ask, ExecTarget, Requester};
    let dead = Process {
        session: S1,
        pid: "100",
        instance: "h#boot1",
    };
    let resumed = Process {
        session: S1,
        pid: "200",
        instance: "h#boot2",
    };
    let db = db();
    let a = new_task(&db, "task:a", "Implement");
    with(&db, move |c, m| {
        started_with_inbox(c, m, &dead, "/w", "startup", None, T0).unwrap();
        started_with_inbox(c, m, &resumed, "/w", "resume", None, T0 + MIN).unwrap();
        bind(c, S1, "a1", a);
        let filer = Requester {
            session: S1.to_owned(),
            agent_type: Some("implementer".to_owned()),
            agent_id: Some("filer".to_owned()),
            role: "implementer".to_owned(),
            task: None,
        };
        let ask = Ask {
            target: ExecTarget::Host,
            dir: "/w".to_owned(),
            dir_side: ExecTarget::Host,
            argv: vec!["/bin/true".to_owned()],
            reason: "check".to_owned(),
            pin: None,
            timeout_ms: None,
        };
        exec::request(c, m, &filer, &ask, T0 + 2 * MIN).unwrap();
        // The sweep, ten minutes on.
        assert!(gone(c, m, &dead, T0 + 12 * MIN).unwrap());
    });
    let ends = db.read(|c| subagent_ends(c, S1)).unwrap();
    assert!(
        ends.is_empty(),
        "the resumed process still runs them: {ends:?}"
    );

    with(&db, move |c, m| {
        ended(c, m, &resumed, "exit", T0 + 20 * MIN).unwrap();
    });
    let ends = db.read(|c| subagent_ends(c, S1)).unwrap();
    assert_eq!(
        (ends.get("a1").copied(), ends.get("filer").copied()),
        (Some(T0 + 20 * MIN), Some(T0 + 20 * MIN)),
        "a bound subagent and one known only by its run request"
    );

    // A `gone` that ends no row writes nothing, even for a subagent with no end.
    let b = new_task(&db, "task:b", "Late");
    with(&db, move |c, m| {
        bind(c, S1, "late", b);
        assert!(!gone(c, m, &resumed, T0 + 30 * MIN).unwrap());
    });
    let ends = db.read(|c| subagent_ends(c, S1)).unwrap();
    assert_eq!(ends.get("late"), None);
}

/// A subagent continued after it finished (a `SendMessage` to a finished agent, which Claude Code
/// resumes from its transcript) runs again from its first hook event after its end, until its next
/// stop. Operator report 2026-12-15: under "running until it has an end" the resumed approve-by-change
/// implementer read finished for its whole second run. The latest end still wins over earlier
/// activity, so its next stop is never swallowed (review round 4 of the first rule), and only the hook
/// events that record activity reopen an end, never a step the subagent wrote.
#[test]
fn a_continued_subagent_runs_again_from_its_activity_until_its_next_stop() {
    use crate::claude_session::{subagent_active, subagent_activity_due, subagent_ended};
    let db = db();
    let a = new_task(&db, "task:a", "Implement");
    with(&db, move |c, m| {
        registry(c, S1, T0);
        bind(c, S1, "agent-x", a);
        subagent_active(c, m, S1, "agent-x", Some("implementer"), T0 + MIN).unwrap();
    });
    let x_end = |db: &Db| one(db, hint(S1), Vec::new()).agents[1].ended_ms;
    assert_eq!(x_end(&db), None, "started: running");

    with(&db, move |c, m| {
        subagent_ended(c, m, S1, "agent-x", T0 + 2 * MIN).unwrap();
    });
    assert_eq!(x_end(&db), Some(T0 + 2 * MIN), "ended: finished");

    // A step after its end, and a live ticket the summary is handed, are not activity: only a hook
    // event recorded through `subagent_active` is.
    with(&db, move |c, _| {
        c.execute(
            &format!(
                "INSERT INTO workflow_transitions (txn_id, item_id, at, event, from_phase, to_phase,
                                                   role, actor)
                 VALUES ('t', ?2, {ISO}, 'submit', 'implement', 'review', 'implementer',
                         'implementer@agent-x')"
            ),
            params![T0 + 3 * MIN, a.get()],
        )
        .unwrap();
    });
    assert_eq!(x_end(&db), Some(T0 + 2 * MIN), "a step does not reopen it");
    let in_call = vec![LiveAgent {
        session: S1.into(),
        agent_id: Some("agent-x".into()),
        agent_type: None,
        minted_by: 0,
    }];
    assert_eq!(
        one(&db, hint(S1), in_call).agents[1].ended_ms,
        Some(T0 + 2 * MIN)
    );

    // Resumed: its first hook event after the end makes it run again.
    assert!(db
        .read(|c| subagent_activity_due(c, S1, "agent-x", None, T0 + 4 * MIN))
        .unwrap());
    with(&db, move |c, m| {
        subagent_active(c, m, S1, "agent-x", None, T0 + 4 * MIN).unwrap();
    });
    assert_eq!(x_end(&db), None, "active again: running");
    // Its later tool calls change nothing, so they need no write.
    assert!(!db
        .read(|c| subagent_activity_due(
            c,
            S1,
            "agent-x",
            Some("implementer"),
            T0 + 4 * MIN + 30_000
        ))
        .unwrap());
    assert!(db
        .read(|c| subagent_activity_due(c, S1, "agent-x", Some("reviewer"), T0 + 4 * MIN + 30_000))
        .unwrap());
    with(&db, move |c, m| {
        subagent_active(c, m, S1, "agent-x", None, T0 + 4 * MIN + 30_000).unwrap();
    });
    let act = db
        .read(|c| crate::claude_session::subagent_activity(c, S1))
        .unwrap()
        .remove("agent-x")
        .unwrap();
    assert_eq!(
        (act.agent_type.as_deref(), act.started_at, act.last_active),
        (Some("implementer"), T0 + MIN, T0 + 4 * MIN),
        "the type is kept, the start is the first, and the activity moved only when it mattered"
    );

    // Its next stop is never swallowed: it is finished again.
    with(&db, move |c, m| {
        subagent_ended(c, m, S1, "agent-x", T0 + 5 * MIN).unwrap();
        // A stop delivered out of order never moves the end back.
        subagent_ended(c, m, S1, "agent-x", T0 + MIN).unwrap();
    });
    assert_eq!(x_end(&db), Some(T0 + 5 * MIN), "ended again: finished");
    // Activity at the very millisecond of its end is not later than it.
    with(&db, move |c, m| {
        subagent_active(c, m, S1, "agent-x", None, T0 + 5 * MIN).unwrap();
    });
    assert_eq!(x_end(&db), Some(T0 + 5 * MIN));
}

/// A subagent counts from its start, not from when it first speaks to jkb: one only seen active is
/// listed, with its type and the role that type maps to, before it binds to a task or files anything
/// (operator report 2026-12-12: "1 agent running" while four implementers worked). The session's last
/// process end ends it, and ends a continued one again, while a finished one keeps its own end.
#[test]
fn a_started_subagent_is_listed_with_its_type_and_ends_with_its_session() {
    use crate::claude_session::{
        ended, started_with_inbox, subagent_active, subagent_ended, subagent_ends, Process,
    };
    /// An agent's id, type, role and end.
    type Row<'a> = (
        Option<&'a str>,
        Option<&'a str>,
        Option<&'a str>,
        Option<i64>,
    );
    let p = Process {
        session: S1,
        pid: "7",
        instance: "h",
    };
    let db = db();
    with(&db, move |c, m| {
        roles::map_agent_type(c, m, "implementer", Some(Role::Implementer)).unwrap();
        started_with_inbox(c, m, &p, "/w", "startup", None, T0).unwrap();
        subagent_active(c, m, S1, "new", Some("implementer"), T0 + MIN).unwrap();
        subagent_active(c, m, S1, "done", Some("reviewer"), T0 + MIN).unwrap();
        subagent_ended(c, m, S1, "done", T0 + 2 * MIN).unwrap();
        subagent_active(c, m, S1, "again", Some("implementer"), T0 + MIN).unwrap();
        subagent_ended(c, m, S1, "again", T0 + 2 * MIN).unwrap();
        subagent_active(c, m, S1, "again", None, T0 + 3 * MIN).unwrap();
    });
    let card = one(&db, hint(S1), Vec::new());
    let agents: Vec<Row<'_>> = card
        .agents
        .iter()
        .map(|a| {
            (
                a.agent_id.as_deref(),
                a.agent_type.as_deref(),
                a.role.as_deref(),
                a.ended_ms,
            )
        })
        .collect();
    assert_eq!(
        agents[1..],
        [
            (
                Some("again"),
                Some("implementer"),
                Some("implementer"),
                None
            ),
            (Some("done"), Some("reviewer"), None, Some(T0 + 2 * MIN)),
            (Some("new"), Some("implementer"), Some("implementer"), None),
        ]
    );

    with(&db, move |c, m| {
        ended(c, m, &p, "exit", T0 + 6 * MIN).unwrap();
    });
    let ends = db.read(|c| subagent_ends(c, S1)).unwrap();
    assert_eq!(
        (
            ends.get("new").copied(),
            ends.get("again").copied(),
            ends.get("done").copied()
        ),
        (Some(T0 + 6 * MIN), Some(T0 + 6 * MIN), Some(T0 + 2 * MIN)),
        "the running ones end with the session; a finished one keeps its end"
    );

    // Resumed by a new process: none of them runs until it is active again.
    let resumed = Process {
        session: S1,
        pid: "8",
        instance: "h",
    };
    with(&db, move |c, m| {
        started_with_inbox(c, m, &resumed, "/w", "resume", None, T0 + 7 * MIN).unwrap();
    });
    let running: Vec<Option<String>> = one(&db, hint(S1), Vec::new())
        .agents
        .into_iter()
        .filter(|a| a.ended_ms.is_none())
        .map(|a| a.agent_id)
        .collect();
    assert_eq!(running, [None], "only the main agent");
}

/// A subagent that started and has written nothing (a code reviewer reads and reports; an implementer
/// before its first attested write) still says when it started and was last at work, so no running
/// agent reads as never active; its last recorded step stays empty.
#[test]
fn a_started_silent_subagent_says_when_it_started_and_was_last_active() {
    use crate::claude_session::{started_with_inbox, subagent_active, subagent_ended, Process};
    let p = Process {
        session: S1,
        pid: "7",
        instance: "h",
    };
    let db = db();
    with(&db, move |c, m| {
        started_with_inbox(c, m, &p, "/w", "startup", None, T0).unwrap();
        subagent_active(c, m, S1, "quiet", Some("reviewer"), T0 + MIN).unwrap();
        subagent_active(c, m, S1, "resumed", Some("implementer"), T0 + MIN).unwrap();
        subagent_ended(c, m, S1, "resumed", T0 + 2 * MIN).unwrap();
        subagent_active(c, m, S1, "resumed", None, T0 + 3 * MIN).unwrap();
    });
    let card = one(&db, hint(S1), Vec::new());
    let find = |id: &str| {
        card.agents
            .iter()
            .find(|a| a.agent_id.as_deref() == Some(id))
            .unwrap()
            .clone()
    };
    let quiet = find("quiet");
    assert_eq!(quiet.last_event_ms, None);
    assert_eq!(quiet.started_ms, Some(T0 + MIN));
    assert_eq!(quiet.last_active_ms, Some(T0 + MIN));
    let resumed = find("resumed");
    assert_eq!(resumed.started_ms, Some(T0 + MIN));
    assert_eq!(resumed.last_active_ms, Some(T0 + 3 * MIN));
    let main = &card.agents[0];
    assert_eq!(main.started_ms, None);
    assert_eq!(main.last_active_ms, main.last_event_ms);
}

/// Activity is refused for a malformed session or an empty agent id, and pruned with its session.
#[test]
fn subagent_activity_is_checked_and_goes_with_its_session() {
    use crate::claude_session::{started_with_inbox, subagent_active, subagent_activity, Process};
    let db = db();
    let bad = db.write_txn("test", |c, m| {
        subagent_active(c, m, "not a session", "agent-x", None, T0)
    });
    assert!(bad.is_err(), "{bad:?}");
    let empty = db.write_txn("test", |c, m| subagent_active(c, m, S1, "", None, T0));
    assert!(empty.is_err(), "{empty:?}");

    with(&db, |c, m| {
        registry(c, S1, T0);
        subagent_active(c, m, S1, "agent-x", Some(""), T0).unwrap();
    });
    let act = db.read(|c| subagent_activity(c, S1)).unwrap();
    assert_eq!(act["agent-x"].agent_type, None, "an empty type is none");
    with(&db, |c, m| {
        let p = Process {
            session: S2,
            pid: "8",
            instance: "h",
        };
        started_with_inbox(c, m, &p, "/w", "startup", None, T0 + 400 * 24 * 60 * MIN).unwrap();
    });
    let left = db.read(|c| subagent_activity(c, S1)).unwrap();
    assert!(left.is_empty(), "{left:?}");
}

mod cost;
mod grant;
mod work;

/// A session's card carries the designs it approved without the operator, newest first, for the
/// header's count: the approvals feed's own rows, so the two cannot disagree.
#[test]
fn a_card_lists_the_designs_its_session_approved_without_the_operator() {
    use crate::workflow::store::{fire, set_strategy, Actor};
    use crate::workflow::WorkflowEvent;
    let db = db();
    let a = new_task(&db, "task:a", "Alpha");
    let b = new_task(&db, "task:b", "Beta");
    with(&db, move |c, m| {
        registry(c, S1, T0);
        for (id, approver) in [
            (
                a,
                Actor {
                    roles: vec![Role::Coordinator],
                    principal: format!("session:{S1}"),
                    session: None,
                },
            ),
            (b, Actor::operator()),
        ] {
            set_strategy(c, m, id, "coordinated", &Actor::operator()).unwrap();
            let designer = Actor {
                roles: vec![Role::Designer],
                principal: "d@1".to_owned(),
                session: None,
            };
            fire(
                c,
                m,
                id,
                WorkflowEvent::SubmitDesign,
                &designer,
                None,
                None,
                Some(&[]),
            )
            .unwrap();
            fire(
                c,
                m,
                id,
                WorkflowEvent::ApproveDesign,
                &approver,
                None,
                None,
                None,
            )
            .unwrap();
        }
    });
    let card = one(&db, hint(S1), vec![]);
    let approved: Vec<&str> = card.approved.iter().map(|x| x.task.uid.as_str()).collect();
    assert_eq!(approved, ["task:a"]);
    assert_eq!(card.approved[0].task.title, "Alpha");
    assert!(one(&db, hint(S2), vec![]).approved.is_empty());
}
