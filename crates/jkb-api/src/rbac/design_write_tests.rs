//! Design text writes name their task (the strategy-held design edits design): the dispatch admits
//! them by the task's phase, the caller's role and the task's strategy; a session the operator
//! registered as a designer is held to its scope; and the file-edit question is answered as the
//! call's ticket would resolve.

use std::sync::Arc;

use serde_json::{json, Value};

use super::{Caller, Tickets};
use crate::{ApiError, Backend, ErrorCode, LocalBackend, Request, Response};

fn call(b: &LocalBackend, r: Value) -> Result<Response, ApiError> {
    b.call(serde_json::from_value(crate::test_repo::in_repo(b, r)).expect("request parses"))
}

#[allow(clippy::needless_pass_by_value)]
fn ok(b: &LocalBackend, r: Value) -> Response {
    call(b, r.clone()).unwrap_or_else(|e| panic!("{r}: {e:?}"))
}

#[allow(clippy::needless_pass_by_value)]
fn refused(b: &LocalBackend, r: Value) -> ApiError {
    let e = call(b, r.clone()).expect_err(&r.to_string());
    assert_eq!(e.code, ErrorCode::Forbidden, "{r}: {e:?}");
    e
}

struct Kb {
    db: jkb_core::Db,
    op: LocalBackend,
    tickets: Arc<Tickets>,
    container: String,
}

impl Kb {
    fn new() -> Self {
        let db = jkb_core::Db::open_in_memory().unwrap();
        crate::test_repo::know(&db, &["jkb", "other"]);
        let tickets = Arc::new(Tickets::default());
        let op = LocalBackend::new(db.clone()).with_tickets(Arc::clone(&tickets));
        let container = match ok(&op, json!({ "op": "role.rotate_container" })) {
            Response::Granted { token, .. } => token,
            other => panic!("{other:?}"),
        };
        for (t, r) in [
            ("jkb-designer", "designer"),
            ("jkb-implementer", "implementer"),
            ("jkb-reviewer", "reviewer"),
        ] {
            ok(&op, json!({ "op": "role.map", "agent_type": t, "role": r }));
        }
        Self {
            db,
            op,
            tickets,
            container,
        }
    }

    fn as_token(&self, token: &str) -> LocalBackend {
        LocalBackend::new(self.db.clone())
            .with_tickets(Arc::clone(&self.tickets))
            .with_caller(Caller::Token(token.to_owned()))
    }

    /// A ticket for a call in `session`, by subagent `agent` of type `ty` when named.
    fn ticket(&self, session: &str, agent: Option<(&str, &str)>, tool: &str) -> LocalBackend {
        let hook = self.as_token(&self.container);
        match ok(
            &hook,
            json!({ "op": "attest.mint", "session": session, "agent_id": agent.map(|a| a.0),
                    "agent_type": agent.map(|a| a.1), "tool_use_id": tool }),
        ) {
            Response::Ticket { token } => self.as_token(&token),
            other => panic!("{other:?}"),
        }
    }

    fn grant(&self, role: &str) -> LocalBackend {
        match ok(
            &self.op,
            json!({ "op": "role.grant", "role": role, "agent": format!("{role}-agent") }),
        ) {
            Response::Granted { token, .. } => self.as_token(&token),
            other => panic!("{other:?}"),
        }
    }

    fn design(&self, repo: &str, body: &str, under: Option<&str>) -> String {
        match ok(
            &self.op,
            json!({ "op": "design.create", "repo": repo, "title": "D", "body": body,
                    "under": under }),
        ) {
            Response::DesignCreated { design } => design.uid,
            other => panic!("{other:?}"),
        }
    }

    /// A task planned under `design`'s first step.
    fn task(&self, design: &str) -> String {
        let step = match ok(
            &self.op,
            json!({ "op": "design.plan_create", "uid": design, "title": "P", "steps": ["one"] }),
        ) {
            Response::DesignPlan { plan } => plan.steps[0].uid.clone(),
            other => panic!("{other:?}"),
        };
        match ok(
            &self.op,
            json!({ "op": "task.add", "text": "the work", "under": step }),
        ) {
            Response::Added { added } => added.uid,
            other => panic!("{other:?}"),
        }
    }

    fn at(&self, task: &str, strategy: &str, phase: &str) {
        ok(
            &self.op,
            json!({ "op": "workflow.set", "uid": task, "strategy": strategy }),
        );
        if phase != "design" {
            ok(
                &self.op,
                json!({ "op": "workflow.fire", "uid": task, "event": "override", "to": phase,
                        "reason": "a test puts it there" }),
            );
        }
    }

    fn base(&self, design: &str) -> String {
        match ok(&self.op, json!({ "op": "design.cat", "uid": design })) {
            Response::DesignText { design } => design.version,
            other => panic!("{other:?}"),
        }
    }

    fn insert(&self, design: &str, task: Option<&str>) -> Value {
        let mut r = json!({ "op": "design.edit", "uid": design, "base": self.base(design),
                            "edit": { "how": "insert_after", "find": "Hello", "text": " there" } });
        if let Some(t) = task {
            r["task"] = json!(t);
        }
        r
    }

    fn register(&self, session: &str, scope: &Value) {
        let mut r = json!({ "op": "session.role", "session": session, "role": "designer" });
        for (k, v) in scope.as_object().unwrap() {
            r[k] = v.clone();
        }
        ok(&self.op, r);
    }
}

#[test]
fn a_coordinator_edits_design_text_only_for_a_task_its_strategy_lets_it_in_that_phase() {
    let kb = Kb::new();
    let d = kb.design("jkb", "Hello world.", None);
    let t = kb.task(&d);
    let coord = kb.ticket("s1", None, "c1");
    let e = refused(&coord, kb.insert(&d, None));
    assert!(e.message.contains("--task"), "{e:?}");
    // At `design`: the designer's.
    kb.at(&t, "coordinated", "design");
    let e = refused(&coord, kb.insert(&d, Some(&t)));
    assert!(e.message.contains("`design`"), "{e:?}");
    // Under design-reviewed, never.
    for phase in ["design_review", "implement", "review", "landable"] {
        kb.at(&t, "design-reviewed", phase);
        refused(&coord, kb.insert(&d, Some(&t)));
    }
    // Under coordinated, in design_review.
    kb.at(&t, "coordinated", "design_review");
    ok(&coord, kb.insert(&d, Some(&t)));
    kb.at(&t, "coordinated", "implement");
    refused(&coord, kb.insert(&d, Some(&t)));
    kb.at(&t, "coordinated", "landed");
    refused(&coord, kb.insert(&d, Some(&t)));
    // Never creates, splits or moves a design, whatever the task.
    kb.at(&t, "coordinated", "design_review");
    let e = refused(
        &coord,
        json!({ "op": "design.create", "repo": "jkb", "title": "x", "task": t }),
    );
    assert!(e.message.contains("create or restructure"), "{e:?}");
    let other = kb.design("jkb", "Other.", None);
    refused(
        &coord,
        json!({ "op": "design.move", "uid": other, "under": d, "task": t }),
    );
    refused(
        &coord,
        json!({ "op": "design.split", "uid": d, "base": kb.base(&d), "task": t }),
    );
    // The operator always may.
    ok(&kb.op, kb.insert(&d, None));
}

/// Sending a change back rewrites the design's text, so it is a task-keyed text write: a coordinator
/// names its task and is held to the strategy's phases, like any other text write.
#[test]
fn a_coordinator_sends_a_change_back_only_where_its_strategy_lets_it_edit() {
    let kb = Kb::new();
    let d = kb.design("jkb", "Hello world.", None);
    let t = kb.task(&d);
    let span = match ok(
        &kb.op,
        json!({ "op": "design.span", "uid": d, "base": kb.base(&d), "find": "Hello world.",
                "reviewer": "claude" }),
    ) {
        Response::DesignWritten { written } => written.span.unwrap(),
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        json!({ "op": "design.approve", "span": span, "base": kb.base(&d) }),
    );
    // The change is written for T, so T's coordinator may retract it where it may edit.
    ok(&kb.op, kb.insert(&d, Some(&t)));
    let change = match ok(&kb.op, json!({ "op": "design.cat", "uid": d })) {
        Response::DesignText { design } => design.spans[0].changes[0].word.clone(),
        other => panic!("{other:?}"),
    };
    let send_back = |task: Option<&str>| {
        let mut r = json!({ "op": "design.send_back", "span": span, "change": change,
                            "base": kb.base(&d) });
        if let Some(t) = task {
            r["task"] = json!(t);
        }
        r
    };
    let coord = kb.ticket("s1", None, "c1");
    let e = refused(&coord, send_back(None));
    assert!(e.message.contains("--task"), "{e:?}");
    for phase in ["design_review", "implement"] {
        kb.at(&t, "design-reviewed", phase);
        refused(&coord, send_back(Some(&t)));
    }
    kb.at(&t, "coordinated", "design_review");
    ok(&coord, send_back(Some(&t)));
}

#[test]
fn an_attested_designer_writes_its_tasks_design_at_design_without_naming_it() {
    let kb = Kb::new();
    let d = kb.design("jkb", "Hello world.", None);
    let t = kb.task(&d);
    let u = kb.task(&d);
    let designer = kb.ticket("s1", Some(("ag1", "jkb-designer")), "d1");
    // Unbound and naming T: bound by the write.
    ok(&designer, kb.insert(&d, Some(&t)));
    // Bound: the task defaults from the binding.
    let designer = kb.ticket("s1", Some(("ag1", "jkb-designer")), "d2");
    ok(&designer, kb.insert(&d, None));
    // Another task is out of scope.
    let e = refused(&designer, kb.insert(&d, Some(&u)));
    assert!(e.message.contains("scoped to another task"), "{e:?}");
    // Past `design`, refused.
    kb.at(&t, "design-reviewed", "implement");
    let designer = kb.ticket("s1", Some(("ag1", "jkb-designer")), "d3");
    refused(&designer, kb.insert(&d, None));
}

/// A designer whose deliverable is a new design creates it under its own task, and then edits and
/// spans it, its binding standing in for `--task`.
#[test]
fn a_bound_designer_creates_the_design_its_task_is_for_and_edits_and_spans_it() {
    let kb = Kb::new();
    let d = kb.design("jkb", "Hello world.", None);
    let t = kb.task(&d);
    ok(
        &kb.ticket("s1", Some(("ag1", "jkb-designer")), "d0"),
        json!({ "op": "role.bind", "uid": t }),
    );
    let designer = kb.ticket("s1", Some(("ag1", "jkb-designer")), "d1");
    let made = match ok(
        &designer,
        json!({ "op": "design.create", "repo": "jkb", "title": "Vision", "body": "Hello pillars." }),
    ) {
        Response::DesignCreated { design } => design.uid,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.ticket("s1", Some(("ag1", "jkb-designer")), "d2"),
        kb.insert(&made, None),
    );
    ok(
        &kb.ticket("s1", Some(("ag1", "jkb-designer")), "d3"),
        json!({ "op": "design.span", "uid": made, "base": kb.base(&made), "find": "pillars.",
                "reviewer": "claude" }),
    );
}

#[test]
fn an_unscoped_designer_grant_writes_without_a_task() {
    let kb = Kb::new();
    let d = kb.design("jkb", "Hello world.", None);
    ok(&kb.grant("designer"), kb.insert(&d, None));
    let e = refused(&kb.grant("coordinator"), kb.insert(&d, None));
    assert!(e.message.contains("--task"), "{e:?}");
}

#[test]
fn a_session_registered_for_one_design_writes_it_and_its_children_and_nothing_else() {
    let kb = Kb::new();
    let d = kb.design("jkb", "Hello world.", None);
    let child = kb.design("jkb", "Hello child.", Some(&d));
    let e_design = kb.design("jkb", "Hello else.", None);
    kb.register("sess-d", &json!({ "design": d }));
    let s = || kb.ticket("sess-d", None, "x");
    ok(&s(), kb.insert(&d, None));
    ok(&s(), kb.insert(&child, None));
    let e = refused(&s(), kb.insert(&e_design, None));
    assert!(e.message.contains("not its design"), "{e:?}");
    ok(
        &s(),
        json!({ "op": "design.create", "repo": "jkb", "title": "Nested", "under": d }),
    );
    refused(
        &s(),
        json!({ "op": "design.create", "repo": "jkb", "title": "Loose" }),
    );
    // Nothing else: no task writes, no approvals.
    refused(&s(), json!({ "op": "task.add", "text": "x" }));
    let span = match ok(
        &kb.op,
        json!({ "op": "design.span", "uid": d, "base": kb.base(&d), "find": "world.",
                "reviewer": "claude" }),
    ) {
        Response::DesignWritten { written } => written.span.unwrap(),
        other => panic!("{other:?}"),
    };
    refused(
        &s(),
        json!({ "op": "design.approve", "span": span, "base": kb.base(&d) }),
    );
    // Reading is its.
    ok(&s(), json!({ "op": "design.cat", "uid": e_design }));
    // A main session of another session is still the coordinator.
    refused(&kb.ticket("sess-other", None, "y"), kb.insert(&d, None));
}

#[test]
fn a_session_registered_for_a_repo_creates_edits_and_spans_its_designs_and_no_other_repos() {
    let kb = Kb::new();
    let other_repo = kb.design("other", "Hello there.", None);
    kb.register("sess-r", &json!({ "repo": "jkb" }));
    let s = || kb.ticket("sess-r", None, "x");
    // A design that does not exist yet: made under designs/jkb.
    let made = match ok(
        &s(),
        json!({ "op": "design.create", "repo": "jkb", "title": "Onboarding", "body": "Hello repo." }),
    ) {
        Response::DesignCreated { design } => design.uid,
        other => panic!("{other:?}"),
    };
    ok(&s(), kb.insert(&made, None));
    ok(
        &s(),
        json!({ "op": "design.span", "uid": made, "base": kb.base(&made), "find": "repo.",
                "reviewer": "claude" }),
    );
    // And one the operator made there earlier.
    let earlier = kb.design("jkb", "Hello earlier.", None);
    ok(&s(), kb.insert(&earlier, None));
    // Not another repo's.
    let e = refused(&s(), kb.insert(&other_repo, None));
    assert!(e.message.contains("not one of its repo's designs"), "{e:?}");
    refused(
        &s(),
        json!({ "op": "design.create", "repo": "other", "title": "Elsewhere" }),
    );
    // No approving, no landing, nothing else.
    refused(
        &s(),
        json!({ "op": "design.approve_changes", "uid": made, "base": kb.base(&made) }),
    );
    refused(&s(), json!({ "op": "workflow.observe", "uid": "task:x" }));
    refused(&s(), json!({ "op": "task.add", "text": "x" }));
    // Registering takes exactly one scope.
    let e = call(
        &kb.op,
        json!({ "op": "session.role", "session": "sess-x", "role": "designer",
                "repo": "jkb", "design": made }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    // And only the operator registers.
    refused(
        &kb.ticket("sess-r", None, "z"),
        json!({ "op": "session.role", "session": "sess-r", "role": "designer", "repo": "other" }),
    );
}

#[test]
fn a_session_registered_as_operator_stays_at_the_credential_s_ceiling() {
    let kb = Kb::new();
    let d = kb.design("jkb", "Hello world.", None);
    ok(
        &kb.op,
        json!({ "op": "session.role", "session": "sess-o", "role": "operator", "repo": "jkb" }),
    );
    let s = kb.ticket("sess-o", None, "x");
    match ok(&s, json!({ "op": "role.whoami" })) {
        Response::WhoAmI { whoami } => assert_eq!(whoami.roles, ["coordinator"]),
        other => panic!("{other:?}"),
    }
    refused(&s, kb.insert(&d, None));
}

fn may_edit(kb: &Kb, session: &str, agent: Option<(&str, &str)>) -> super::MayEdit {
    let hook = kb.as_token(&kb.container);
    match hook
        .call(Request::AttestMayEdit {
            session: session.to_owned(),
            agent_id: agent.map(|a| a.0.to_owned()),
            agent_type: agent.map(|a| a.1.to_owned()),
        })
        .unwrap()
    {
        Response::MayEdit { may } => may,
        other => panic!("{other:?}"),
    }
}

#[test]
fn only_an_implementer_may_edit_files_and_only_the_credential_asks() {
    let kb = Kb::new();
    let main = may_edit(&kb, "s1", None);
    assert!(!main.allowed);
    assert_eq!(main.principal, "session:s1");
    assert!(main.reason.unwrap().contains("spawn an implementer"));
    assert!(may_edit(&kb, "s1", Some(("a1", "jkb-implementer"))).allowed);
    for ty in ["general-purpose", "jkb-designer", "jkb-reviewer"] {
        assert!(!may_edit(&kb, "s1", Some(("a2", ty))).allowed, "{ty}");
    }
    kb.register("sess-d", &json!({ "repo": "jkb" }));
    assert!(
        !may_edit(&kb, "sess-d", None).allowed,
        "a registered designer builds nothing"
    );
    let e = kb
        .ticket("s1", None, "t")
        .call(Request::AttestMayEdit {
            session: "s1".into(),
            agent_id: None,
            agent_type: None,
        })
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden);
}

/// Every design-class op is classed as a text write or not, by the exhaustive classifier.
#[test]
fn the_design_text_writes_are_exactly_the_ones_the_design_names() {
    let text = [
        json!({ "op": "design.edit", "uid": "d", "base": "b",
                "edit": { "how": "insert_after", "find": "x", "text": "y" } }),
        json!({ "op": "design.apply", "uid": "d", "update": "AA==" }),
        json!({ "op": "design.create", "repo": "r", "title": "t" }),
        json!({ "op": "design.split", "uid": "d", "base": "b" }),
        json!({ "op": "design.move", "uid": "d", "under": "e" }),
        json!({ "op": "design.undo_change", "uid": "d", "base": "b", "change": "x.1.2" }),
        json!({ "op": "design.send_back", "span": "span:x", "change": "1.2", "base": "b" }),
    ];
    let not_text = [
        json!({ "op": "design.undo_change", "uid": "d", "base": "b", "change": "x.1.2",
                "note": "why" }),
        json!({ "op": "design.span", "uid": "d", "base": "b", "find": "x" }),
        json!({ "op": "design.stage", "span": "s", "step": "p" }),
        json!({ "op": "design.thread_reply", "thread": "t", "text": "x" }),
        json!({ "op": "design.plan_step", "plan": "p", "text": "x" }),
        json!({ "op": "design.plan_split_step", "step": "s", "text": "x", "uids": ["t"] }),
        json!({ "op": "design.target", "uid": "d", "path": "docs/x.md" }),
        json!({ "op": "design.grant_record", "design": "d", "task": "task:t" }),
    ];
    for r in text {
        let req: Request = serde_json::from_value(r.clone()).unwrap();
        assert_eq!(req.design_text_task(), Some(None), "{r}");
        let mut with = r.clone();
        with["task"] = json!("task:t");
        let req: Request = serde_json::from_value(with).unwrap();
        assert_eq!(req.design_text_task(), Some(Some("task:t")), "{r}");
    }
    for r in not_text {
        let req: Request = serde_json::from_value(r.clone()).unwrap();
        assert_eq!(req.design_text_task(), None, "{r}");
    }
}

/// A record edit's grant widens what a task's designer may write, so it is a shared op: the one
/// dispatch refuses it to every principal held to a task — an attested designer bound to the very
/// task, a task-scoped grant token, a session registered as a designer of the design — and admits
/// the coordinator's unscoped session, after which the task's designer writes the granted design.
#[test]
fn only_a_principal_held_to_no_task_grants_a_record_edit() {
    let kb = Kb::new();
    let sprint = kb.design("jkb", "Hello sprint.", None);
    let recorded = kb.design("jkb", "Hello record.", None);
    let t = kb.task(&sprint);
    let grant = json!({ "op": "design.grant_record", "design": recorded, "task": t });
    // The designer held to T: bound by a write to its own design, then refused the grant, and
    // still refused the recorded design.
    ok(
        &kb.ticket("s1", Some(("ag1", "jkb-designer")), "d0"),
        kb.insert(&sprint, Some(&t)),
    );
    let designer = || kb.ticket("s1", Some(("ag1", "jkb-designer")), "d1");
    let e = refused(&designer(), grant.clone());
    assert!(e.message.contains("held to one task"), "{e:?}");
    let e = call(&designer(), kb.insert(&recorded, None)).unwrap_err();
    assert!(e.message.contains("is not its design"), "{e:?}");
    // A task-scoped grant token, of a role that holds `design`.
    for role in ["designer", "coordinator"] {
        let scoped = match ok(
            &kb.op,
            json!({ "op": "role.grant", "role": role, "task": t, "agent": "x" }),
        ) {
            Response::Granted { token, .. } => kb.as_token(&token),
            other => panic!("{other:?}"),
        };
        let e = refused(&scoped, grant.clone());
        assert!(e.message.contains("held to one task"), "{role}: {e:?}");
    }
    // A session the operator registered as the recorded design's designer.
    kb.register("sess-d", &json!({ "design": recorded }));
    refused(&kb.ticket("sess-d", None, "x"), grant.clone());
    // Roles without `design`.
    for role in ["implementer", "reviewer"] {
        refused(&kb.grant(role), grant.clone());
    }
    // The coordinator's own session grants it; a second grant writes nothing.
    let coord = kb.ticket("s1", None, "c1");
    match ok(&coord, grant.clone()) {
        Response::RecordGranted { granted, .. } => assert!(granted),
        other => panic!("{other:?}"),
    }
    match ok(&kb.ticket("s1", None, "c2"), grant) {
        Response::RecordGranted { granted, .. } => assert!(!granted),
        other => panic!("{other:?}"),
    }
    // The designer now writes the recorded design, and nothing beside it.
    ok(&designer(), kb.insert(&recorded, None));
    let other = kb.design("jkb", "Hello other.", None);
    let e = call(&designer(), kb.insert(&other, None)).unwrap_err();
    assert!(e.message.contains("is not its design"), "{e:?}");
    // `task.show` and `task.facts` name the grant.
    match ok(&kb.op, json!({ "op": "task.show", "uid": t })) {
        Response::Task { task, .. } => assert_eq!(task.record_grants, vec![recorded.clone()]),
        other => panic!("{other:?}"),
    }
    match ok(&kb.op, json!({ "op": "task.facts", "uid": t })) {
        Response::TaskState { state } => assert_eq!(state.record_grants, vec![recorded]),
        other => panic!("{other:?}"),
    }
}
