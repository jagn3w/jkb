use rusqlite::{params, Connection};

use super::{summaries, LiveAgent, SessionCard, SessionHint, SessionName, MAX_SUMMARY_SESSIONS};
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
        "INSERT INTO claude_sessions (session, pid, instance, cwd, started_at, start_source, seen_at)
         VALUES (?1, '7', 'h', '/w', ?2, 'startup', ?2)",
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
        let d = design::create(c, m, "jkb", "The parser", "Some text.").unwrap();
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
            ("lands", vec!["operator"])
        ]
    );
    assert_eq!((s.repeated_rounds, s.repeated_scope.as_str()), (2, "file"));

    let b = &card.holds[1];
    assert_eq!(b.phase.as_deref(), Some("implement"));
    assert_eq!(b.bound_agents, ["agent-x"]);
    let s = b.strategy.as_ref().unwrap();
    assert_eq!((s.name.as_str(), s.pinned), ("coordinated", true));
    assert_eq!(s.toggles[0].roles, ["operator", "coordinator"]);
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
    let grant = db.write_txn("test", roles::rotate_container).unwrap().0;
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
    let container = db.write_txn("test", roles::rotate_container).unwrap().0;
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
    assert_eq!(h.review_rounds, 0);
    // Older clients read none of it: each field is left out when it says nothing.
    let json = serde_json::to_value(one(&db, hint(S1), Vec::new()).holds.remove(0)).unwrap();
    assert!(json.get("branch").is_none() && json.get("review_rounds").is_none());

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
