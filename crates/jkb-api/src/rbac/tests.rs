use std::sync::Arc;

use jkb_core::workflow::strategy::PRESETS;
use jkb_core::workflow::GraphId;
use jkb_core::Db;
use jkb_rbac::Grants as _;
use serde_json::json;

use super::{Caller, OpPermission, Tickets, OP_GRANTS};
use crate::{ApiError, Backend, ErrorCode, LocalBackend, Response};

/// The head the landings here name, and a second one: whole object ids, as `task.review_record`
/// requires of the head a review ran against.
const LANDED_HEAD: &str = "abcd000000000000000000000000000000000000";
const OTHER_HEAD: &str = "ef01000000000000000000000000000000000000";

fn call(b: &LocalBackend, r: serde_json::Value) -> Result<Response, ApiError> {
    b.call(serde_json::from_value(crate::test_repo::in_repo(b, r)).expect("request parses"))
}

#[allow(clippy::needless_pass_by_value)] // every call site builds its request inline
fn ok(b: &LocalBackend, r: serde_json::Value) -> Response {
    call(b, r.clone()).unwrap_or_else(|e| panic!("{r}: {e:?}"))
}

#[allow(clippy::needless_pass_by_value)] // every call site builds its request inline
fn refused(b: &LocalBackend, r: serde_json::Value) -> ApiError {
    let e = call(b, r.clone()).expect_err(&r.to_string());
    assert_eq!(e.code, ErrorCode::Forbidden, "{r}: {e:?}");
    e
}

fn add(b: &LocalBackend, text: &str) -> String {
    match ok(b, json!({ "op": "task.add", "text": text })) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    }
}

/// A task in repository `r`, as every session's task is: a landing by anyone but the operator is
/// refused for a task naming no repository, whose protected branches cannot be read.
fn add_in_repo(b: &LocalBackend, text: &str) -> String {
    let uid = add(b, text);
    ok(
        b,
        json!({ "op": "task.tag", "uid": uid, "facet_value": "repo=r", "mode": "set" }),
    );
    uid
}

fn grant(b: &LocalBackend, role: &str, task: Option<&str>, agent: &str) -> (i64, String) {
    match ok(
        b,
        json!({ "op": "role.grant", "role": role, "task": task, "agent": agent }),
    ) {
        Response::Granted { grant, token } => (grant.id, token),
        other => panic!("{other:?}"),
    }
}

/// Record a clean review round of `uid`'s branch `b` at `head`, as a reviewer's `jkb task review
/// record` does: one nit filed under a fresh round, recorded against every task on the branch.
fn approve(b: &LocalBackend, uid: &str, head: &str) {
    for tag in ["repo=r", "branch=b"] {
        ok(
            b,
            json!({ "op": "task.tag", "uid": uid, "facet_value": tag, "mode": "set" }),
        );
    }
    let ns = format!("repos/t/codereviews/{head}");
    ok(
        b,
        json!({ "op": "task.review_file", "run": { "reviewers": 1, "returned": 1 }, "ns": ns,
                "findings": [{ "severity": "nit", "summary": "a nit" }] }),
    );
    ok(
        b,
        json!({ "op": "task.review_record", "repo": "r", "branch": "b", "sha": head,
                "findings": ns }),
    );
}

/// An operator backend, and a way to make one serving a token on the same database.
struct Kb {
    db: Db,
    op: LocalBackend,
    tickets: Arc<Tickets>,
}

impl Kb {
    fn new() -> Self {
        let db = Db::open_in_memory().unwrap();
        let tickets = Arc::new(Tickets::default());
        Self {
            op: LocalBackend::new(db.clone()).with_tickets(Arc::clone(&tickets)),
            db,
            tickets,
        }
    }

    fn as_token(&self, token: &str) -> LocalBackend {
        LocalBackend::new(self.db.clone())
            .with_tickets(Arc::clone(&self.tickets))
            .with_caller(Caller::Token(token.to_owned()))
    }
}

#[test]
fn the_op_table_is_sound_and_only_the_operator_administers() {
    assert_eq!(OP_GRANTS.check(), vec![]);
    for role in [
        jkb_core::roles::Role::Coordinator,
        jkb_core::roles::Role::Designer,
        jkb_core::roles::Role::Implementer,
        jkb_core::roles::Role::Reviewer,
        jkb_core::roles::Role::SystemicReviewer,
    ] {
        assert!(!OP_GRANTS.permits(role, OpPermission::Admin), "{role:?}");
        assert!(!OP_GRANTS.permits(role, OpPermission::Land), "{role:?}");
        assert!(!OP_GRANTS.permits(role, OpPermission::Attest), "{role:?}");
    }
}

/// Approving a selection is the operator's alone: `design.approve_selection` is `Admin`, and no
/// role but the operator holds `Admin`. Code Factory's design editor relies on it: its
/// `approveBlocked` (ui/app's `design/editor.ts`) tells every other caller the button cannot be
/// pressed, rather than sending a request this table would refuse.
#[test]
fn approving_a_selection_is_the_operators_alone() {
    let approve = crate::Request::DesignApproveSelection {
        uid: "design:d-1".into(),
        base: "v1".into(),
        find: Some("words".into()),
        occurrence: None,
        start: None,
        end: None,
    };
    assert_eq!(approve.permission(), OpPermission::Admin);
    assert_eq!(
        OP_GRANTS.roles_for(OpPermission::Admin),
        vec![jkb_core::roles::Role::Operator]
    );
}

#[test]
fn an_unknown_token_is_unauthorized_not_the_operator() {
    let kb = Kb::new();
    let e = call(&kb.as_token("nope"), json!({ "op": "kb.ls" })).unwrap_err();
    assert_eq!(e.code, ErrorCode::Unauthorized);
    let e = call(&kb.as_token("t_nope"), json!({ "op": "kb.ls" })).unwrap_err();
    assert_eq!(e.code, ErrorCode::Unauthorized, "an unknown ticket too");
}

#[test]
fn a_scoped_coordinator_writes_its_task_and_nothing_else() {
    let kb = Kb::new();
    let a = add(&kb.op, "task a");
    let b_task = add(&kb.op, "task b");
    let (_, token) = grant(&kb.op, "coordinator", Some(&a), "coord");
    let c = kb.as_token(&token);

    ok(&c, json!({ "op": "task.set", "uid": a, "priority": 2 }));
    let e = refused(
        &c,
        json!({ "op": "task.set", "uid": b_task, "priority": 2 }),
    );
    assert!(e.message.contains("scoped to another task"), "{e:?}");
    ok(&c, json!({ "op": "kb.ls" }));
    let e = refused(&c, json!({ "op": "item.rm", "uid": a }));
    assert!(
        e.message.contains("operator"),
        "the refusal names who may: {e:?}"
    );

    // It mints workers for its own task only, and never another coordinator — nor a reviewer, whose
    // token it would hold, and so review its own work with.
    grant(&c, "implementer", Some(&a), "impl-1");
    refused(
        &c,
        json!({ "op": "role.grant", "role": "implementer", "task": b_task, "agent": "x" }),
    );
    refused(
        &c,
        json!({ "op": "role.grant", "role": "coordinator", "task": a, "agent": "x" }),
    );
    for role in ["reviewer", "systemic_reviewer"] {
        refused(
            &c,
            json!({ "op": "role.grant", "role": role, "task": a, "agent": "x" }),
        );
    }
    let (_, rev) = grant(&kb.op, "reviewer", Some(&a), "rev-1");

    // A reviewer reviews; it does not edit or set status.
    let r = kb.as_token(&rev);
    refused(
        &r,
        json!({ "op": "task.edit", "uid": a, "text": "x", "append": true }),
    );
    refused(&r, json!({ "op": "task.set", "uid": a, "status": "done" }));
    match ok(&r, json!({ "op": "role.whoami" })) {
        Response::WhoAmI { whoami } => {
            assert_eq!(whoami.roles, vec!["reviewer"]);
            assert_eq!(whoami.task.as_deref(), Some(a.as_str()));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn revoking_a_coordinator_locks_out_every_worker_it_minted() {
    let kb = Kb::new();
    let a = add(&kb.op, "task a");
    let (cid, token) = grant(&kb.op, "coordinator", Some(&a), "coord");
    let (_, worker) = grant(&kb.as_token(&token), "implementer", Some(&a), "w");
    match ok(&kb.op, json!({ "op": "role.revoke", "id": cid })) {
        Response::Revoked { count } => assert_eq!(count, 2),
        other => panic!("{other:?}"),
    }
    let e = call(&kb.as_token(&worker), json!({ "op": "kb.ls" })).unwrap_err();
    assert_eq!(e.code, ErrorCode::Unauthorized);
}

#[test]
fn who_lands_is_the_task_strategys_lands_toggle() {
    let kb = Kb::new();
    let a = add_in_repo(&kb.op, "task a");
    let (_, token) = grant(&kb.op, "coordinator", Some(&a), "coord");
    let c = kb.as_token(&token);
    let landed = json!({ "op": "task.landed", "uid": a,
                         "landed": { "repo": "r", "branch": "b", "onto": "o", "head": LANDED_HEAD } });
    let e = refused(&c, landed.clone());
    assert!(e.message.contains("does not let this caller land"), "{e:?}");
    // The coordinator cannot pick the laxer strategy for itself; the operator can.
    refused(
        &c,
        json!({ "op": "workflow.set", "uid": a, "strategy": "autonomous" }),
    );
    ok(
        &kb.op,
        json!({ "op": "workflow.set", "uid": a, "strategy": "autonomous" }),
    );
    // Permitted by role now, and still held to a reviewer's verdict on the head it lands.
    let e = refused(&c, landed.clone());
    assert!(e.message.contains("no reviewer approved"), "{e:?}");
    approve(&kb.op, &a, LANDED_HEAD);
    if let Err(e) = call(&c, landed) {
        assert_ne!(e.code, ErrorCode::Forbidden, "{e:?}");
    }
    // And waiving the review gate stays the operator's under every strategy.
    refused(
        &c,
        json!({ "op": "task.review_waive", "uid": a, "sha": LANDED_HEAD }),
    );
}

#[test]
fn each_role_fires_only_its_own_workflow_step() {
    let kb = Kb::new();
    let a = add(&kb.op, "task a");
    let (_, designer) = grant(&kb.op, "designer", Some(&a), "d");
    let (_, coord) = grant(&kb.op, "coordinator", Some(&a), "c");
    let fire = |b: &LocalBackend, event: &str| match ok(
        b,
        json!({ "op": "workflow.fire", "uid": a, "event": event }),
    ) {
        Response::WorkflowMoved { outcome } => outcome,
        other => panic!("{other:?}"),
    };
    let d = kb.as_token(&designer);
    let moved = fire(&d, "submit_design");
    assert!(moved.moved, "{moved:?}");
    assert_eq!(moved.phase, "design_review");
    let c = kb.as_token(&coord);
    let no = fire(&c, "approve_design");
    assert!(!no.moved);
    assert!(
        no.refusal.as_deref().unwrap_or("").contains("operator"),
        "{no:?}"
    );
    let yes = fire(&kb.op, "approve_design");
    assert_eq!(yes.phase, "implement");
    match ok(&c, json!({ "op": "workflow.show", "uid": a })) {
        Response::Workflow { workflow } => {
            assert_eq!(workflow.phase, "implement");
            assert_eq!(workflow.next_role, "implementer");
            assert!(
                !workflow.caller_acts_next,
                "the coordinator spawns, it does not implement"
            );
            assert!(workflow.may_fire.contains(&"submit_work".to_owned()));
            // The pin row the first move writes, then the two moves.
            assert!(workflow.history.len() == 3, "{:?}", workflow.history);
            assert!(
                workflow.history[0].contains("pin_strategy"),
                "{:?}",
                workflow.history
            );
        }
        other => panic!("{other:?}"),
    }
}

/// A `jkb-systemic-reviewer` subagent, attested through the operator's agent-type map as
/// `scripts/setup.sh` writes it: bound to the task at `systemic_review`, it may fire `submit_systemic`
/// with a written reason and is refused one without; it cannot do another role's step, and it lands
/// nothing.
#[test]
fn an_attested_systemic_reviewer_picks_the_exit_with_a_reason_and_nothing_else() {
    let kb = Kb::new();
    let a = add(&kb.op, "task a");
    ok(
        &kb.op,
        json!({ "op": "workflow.fire", "uid": a, "event": "override", "to": "systemic_review",
                "reason": "review repeated an area" }),
    );
    let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        json!({ "op": "role.map", "agent_type": "jkb-systemic-reviewer",
                "role": "systemic_reviewer" }),
    );
    let hook = kb.as_token(&container);
    let tool = std::cell::Cell::new(0);
    let sys = || {
        tool.set(tool.get() + 1);
        match ok(
            &hook,
            json!({ "op": "attest.mint", "session": "s1", "agent_id": "sr1",
                    "agent_type": "jkb-systemic-reviewer",
                    "tool_use_id": format!("tool-{}", tool.get()) }),
        ) {
            Response::Ticket { token } => kb.as_token(&token),
            other => panic!("{other:?}"),
        }
    };
    let fire = |event: &str, reason: Option<&str>| {
        call(
            &sys(),
            json!({ "op": "workflow.fire", "uid": a, "event": event, "reason": reason }),
        )
    };
    let moved = |r: Result<Response, ApiError>| match r {
        Ok(Response::WorkflowMoved { outcome }) => outcome,
        other => panic!("{other:?}"),
    };
    ok(&sys(), json!({ "op": "role.bind", "uid": a }));
    // Another role's step: refused by the strategy, nothing moves.
    let no = moved(fire("submit_work", None));
    assert!(!no.moved && no.phase == "systemic_review", "{no:?}");
    assert!(
        no.refusal
            .as_deref()
            .unwrap_or("")
            .contains("holds systemic_reviewer"),
        "{no:?}"
    );
    // Its own exit, without a reason: refused, and nothing moves.
    for reason in [None, Some("  ")] {
        let e = fire("submit_systemic", reason).unwrap_err();
        assert!(e.message.contains("needs a written reason"), "{e:?}");
    }
    // Landing is never a systemic reviewer's.
    let e = refused(
        &sys(),
        json!({ "op": "task.land", "uid": a, "landed": { "repo": "r", "branch": "b", "onto": "o" } }),
    );
    assert!(e.message.contains("task.land"), "{e:?}");
    match ok(&kb.op, json!({ "op": "workflow.show", "uid": a })) {
        Response::Workflow { workflow } => assert_eq!(workflow.phase, "systemic_review"),
        other => panic!("{other:?}"),
    }
    // With a reason: back to implementation.
    let yes = moved(fire("submit_systemic", Some("one helper owns the path")));
    assert!(yes.moved && yes.phase == "implement", "{yes:?}");
}

/// The dev container's credential, the tickets it mints for the hook, and what each ticket holds.
#[test]
fn harness_tickets_carry_the_attested_agent_and_bind_it_to_one_task() {
    let kb = Kb::new();
    let a = add(&kb.op, "task a");
    let b_task = add(&kb.op, "task b");
    let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, grant } => {
            assert_eq!(grant.role, "coordinator");
            token
        }
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        json!({ "op": "role.map", "agent_type": "reviewer", "role": "reviewer" }),
    );
    let hook = kb.as_token(&container);
    let mint = |agent_id: Option<&str>, agent_type: Option<&str>, tool: &str| match ok(
        &hook,
        json!({ "op": "attest.mint", "session": "s1", "agent_id": agent_id,
                "agent_type": agent_type, "tool_use_id": tool }),
    ) {
        Response::Ticket { token } => token,
        other => panic!("{other:?}"),
    };

    // The main session holds the container's ceiling — and cannot mint tickets itself.
    let main = kb.as_token(&mint(None, None, "tool-1"));
    ok(&main, json!({ "op": "task.set", "uid": a, "priority": 3 }));
    refused(
        &main,
        json!({ "op": "attest.mint", "session": "s1", "agent_id": "x", "agent_type": "reviewer",
                "tool_use_id": "t" }),
    );

    // A reviewer subagent: bound to the first task it writes, and held there.
    let rev = kb.as_token(&mint(Some("ag1"), Some("reviewer"), "tool-2"));
    refused(
        &rev,
        json!({ "op": "task.edit", "uid": a, "text": "x", "append": true }),
    );
    match ok(&rev, json!({ "op": "workflow.observe", "uid": a })) {
        Response::WorkflowMoved { .. } => {}
        other => panic!("{other:?}"),
    }
    let e = refused(&rev, json!({ "op": "workflow.observe", "uid": b_task }));
    assert!(e.message.contains("scoped to another task"), "{e:?}");

    // An untyped subagent holds no role, and is told how to fix that.
    let gp = kb.as_token(&mint(Some("ag2"), Some("general-purpose"), "tool-3"));
    let e = refused(&gp, json!({ "op": "kb.ls" }));
    assert!(e.message.contains("jkb role map"), "{e:?}");

    // Released at PostToolUse: the ticket stops resolving.
    let tool4 = mint(Some("ag1"), Some("reviewer"), "tool-4");
    match ok(
        &hook,
        json!({ "op": "attest.release", "session": "s1", "tool_use_id": "tool-4" }),
    ) {
        Response::TicketsReleased { count } => assert_eq!(count, 1),
        other => panic!("{other:?}"),
    }
    let e = call(&kb.as_token(&tool4), json!({ "op": "kb.ls" })).unwrap_err();
    assert_eq!(e.code, ErrorCode::Unauthorized);

    // SubagentStop releases every ticket that subagent holds.
    let t5 = mint(Some("ag1"), Some("reviewer"), "tool-5");
    let _t6 = mint(Some("ag1"), Some("reviewer"), "tool-6");
    match ok(
        &hook,
        json!({ "op": "attest.release", "session": "s1", "agent_id": "ag1" }),
    ) {
        Response::TicketsReleased { count } => assert!(count >= 2, "{count}"),
        other => panic!("{other:?}"),
    }
    assert!(call(&kb.as_token(&t5), json!({ "op": "kb.ls" })).is_err());

    // No other grant — not even an operator-minted coordinator — mints tickets.
    let (_, other) = grant(&kb.op, "coordinator", None, "someone");
    refused(
        &kb.as_token(&other),
        json!({ "op": "attest.mint", "session": "s1", "tool_use_id": "t" }),
    );
    // And no agent type may be mapped to operator.
    let e = call(
        &kb.op,
        json!({ "op": "role.map", "agent_type": "evil", "role": "operator" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid);
}

#[test]
fn strategies_list_presets_then_definitions_and_name_the_default() {
    let kb = Kb::new();
    ok(
        &kb.op,
        json!({ "op": "workflow.define", "name": "mine", "describe": "The coordinator lands.",
                "spec": { "graph": "direct", "toggles": { "lands": ["operator", "coordinator"] } } }),
    );
    match ok(&kb.op, json!({ "op": "workflow.strategies" })) {
        Response::Strategies {
            strategies,
            default,
            operator_kinds,
        } => {
            assert_eq!(default, "design-reviewed");
            // The kinds a design may declare, each with what it means: the app keeps no list.
            let kinds: Vec<_> = operator_kinds.iter().map(|k| k.kind.as_str()).collect();
            assert_eq!(kinds, ["security", "cost", "reversal", "flagged"]);
            assert!(operator_kinds.iter().all(|k| !k.describe.is_empty()));
            let names: Vec<_> = strategies.iter().map(|s| s.name.as_str()).collect();
            assert_eq!(
                names,
                vec!["design-reviewed", "coordinated", "autonomous", "mine@1"]
            );
            // A definition carries when its listed version was defined; a preset has no such time,
            // and its JSON omits the field rather than printing `null`.
            assert!(strategies[..3].iter().all(|s| s.defined_at.is_none()));
            let at = strategies[3].defined_at.as_deref().unwrap();
            assert!(at.ends_with('Z') && at.contains('T'), "{at}");
            assert!(serde_json::to_value(&strategies[0])
                .unwrap()
                .get("defined_at")
                .is_none());
            // Each carries its own sentence and its graph's, which the Workflows tab shows under
            // the strategy picker without a second call.
            assert_eq!(strategies[3].describe, "The coordinator lands.");
            assert_eq!(strategies[3].graph, GraphId::Direct.describe());
            assert_eq!(strategies[0].describe, PRESETS[0].describe);
            assert_eq!(strategies[0].graph, GraphId::DesignGate.describe());
            let wire = serde_json::to_value(&strategies[3]).unwrap();
            assert_eq!(wire["describe"], "The coordinator lands.");
            assert_eq!(wire["graph"], GraphId::Direct.describe());
        }
        other => panic!("{other:?}"),
    }
    // A redefinition is listed once, as its newest version.
    ok(
        &kb.op,
        json!({ "op": "workflow.define", "name": "mine", "describe": "The operator lands.",
                "spec": { "graph": "direct", "toggles": { "lands": ["operator"] } } }),
    );
    match ok(&kb.op, json!({ "op": "workflow.strategies" })) {
        Response::Strategies { strategies, .. } => {
            let mine: Vec<_> = strategies.iter().filter(|s| !s.preset).collect();
            assert_eq!(mine.len(), 1);
            assert_eq!(mine[0].name, "mine@2");
            assert_eq!(mine[0].describe, "The operator lands.");
            assert!(mine[0].defined_at.is_some());
        }
        other => panic!("{other:?}"),
    }
    let e = call(
        &kb.op,
        json!({ "op": "workflow.define", "name": "bad", "describe": "Bad.",
                "spec": { "graph": "direct", "toggles": { "lands": ["implementer"] } } }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid);
    // The description is required on the wire and refused empty by the callee.
    let e = serde_json::from_value::<crate::Request>(
        json!({ "op": "workflow.define", "name": "bare", "spec": { "graph": "direct" } }),
    )
    .unwrap_err();
    assert!(e.to_string().contains("describe"), "{e}");
    let e = call(
        &kb.op,
        json!({ "op": "workflow.define", "name": "blank", "describe": "  ",
                "spec": { "graph": "direct" } }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid);
    assert!(e.message.contains("description"), "{e:?}");
}

/// A definition written before descriptions were recorded (V032) has none; it is listed with a
/// fallback naming its graph's sentence, never with an empty description.
#[test]
fn a_definition_without_a_recorded_description_lists_a_fallback() {
    let kb = Kb::new();
    kb.db
        .write_txn("test", |c, _| {
            c.execute(
                "INSERT INTO workflow_strategies (name, version, spec, defined_at)
                 VALUES ('legacy', 1, '{\"graph\":\"direct\"}', 'then')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    match ok(&kb.op, json!({ "op": "workflow.strategies" })) {
        Response::Strategies { strategies, .. } => {
            let legacy = strategies.iter().find(|s| s.name == "legacy@1").unwrap();
            assert_eq!(
                legacy.describe,
                format!(
                    "No description recorded (graph: {})",
                    GraphId::Direct.describe()
                )
            );
            assert_eq!(legacy.graph, GraphId::Direct.describe());
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn rotating_with_keep_keeps_a_live_credential_and_replaces_anything_else() {
    let kb = Kb::new();
    let rotate = |keep: Option<&str>| match ok(
        &kb.op,
        json!({ "op": "role.rotate_container", "keep": keep }),
    ) {
        Response::Granted { grant, token } => (grant.id, token),
        other => panic!("{other:?}"),
    };
    let (id, token) = rotate(None);
    assert_eq!(
        rotate(Some(&token)),
        (id, token.clone()),
        "live: kept as it is"
    );
    let (id2, token2) = rotate(Some("not-a-token"));
    assert_ne!(token2, token, "unknown: rotated");
    assert!(
        call(&kb.as_token(&token), json!({ "op": "kb.ls" })).is_err(),
        "and the old one revoked"
    );
    let (_, token3) = rotate(Some(&token));
    assert_ne!(token3, token, "a revoked one is not kept");
    assert_ne!(id2, 0);
    // A live grant that is not the container's is never kept in its place.
    let a = add(&kb.op, "a");
    let (_, other) = grant(&kb.op, "coordinator", Some(&a), "someone");
    assert_ne!(rotate(Some(&other)).1, other);
}

#[test]
fn a_scoped_caller_adds_only_under_its_task_and_records_only_its_own_review() {
    let kb = Kb::new();
    crate::test_repo::know(&kb.db, &["t"]);
    let a = add(&kb.op, "task a");
    let (_, coord) = grant(&kb.op, "coordinator", Some(&a), "c");
    let c = kb.as_token(&coord);
    let e = refused(&c, json!({ "op": "task.add", "text": "stray" }));
    assert!(e.message.contains("only under it"), "{e:?}");
    ok(
        &c,
        json!({ "op": "task.add", "text": "a subtask", "under": a }),
    );

    // An attested reviewer that has not bound yet may not record a review, and binding is explicit.
    let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        json!({ "op": "role.map", "agent_type": "reviewer", "role": "reviewer" }),
    );
    let ticket = match ok(
        &kb.as_token(&container),
        json!({ "op": "attest.mint", "session": "s", "agent_id": "r1",
                "agent_type": "reviewer", "tool_use_id": "t" }),
    ) {
        Response::Ticket { token } => token,
        other => panic!("{other:?}"),
    };
    let rev = kb.as_token(&ticket);
    let record = json!({ "op": "task.review_record", "repo": "t", "branch": "b",
                         "findings": "reviews/x" });
    let e = refused(&rev, record);
    assert!(e.message.contains("jkb role attach <uid>"), "{e:?}");
    let e = refused(
        &rev,
        json!({ "op": "task.review_file", "run": { "reviewers": 1, "returned": 1 },
                "ns": "repos/t/codereviews/x", "findings": [] }),
    );
    assert!(
        e.message.contains("jkb role attach <uid>"),
        "a filing too: {e:?}"
    );
    ok(&rev, json!({ "op": "role.bind", "uid": a }));
    match ok(&rev, json!({ "op": "role.whoami" })) {
        Response::WhoAmI { whoami } => assert_eq!(whoami.task.as_deref(), Some(a.as_str())),
        other => panic!("{other:?}"),
    }
    // ...and once bound it files the round, as `/jkb-review`'s reviewer does after `jkb role attach`.
    // Under its repository's codereviews, which the task names: `jkb task start` records `repo=`.
    ok(
        &kb.op,
        json!({ "op": "task.tag", "uid": a, "facet_value": "repo=t", "mode": "set" }),
    );
    match ok(
        &rev,
        json!({ "op": "task.review_file", "run": { "reviewers": 1, "returned": 1 },
                "ns": "repos/t/codereviews/x",
                "findings": [{ "severity": "nit", "summary": "a nit" }] }),
    ) {
        Response::ReviewFiled { filed } => assert_eq!(filed.uids.len(), 1),
        other => panic!("{other:?}"),
    }
    let other = add(&kb.op, "task b");
    refused(&rev, json!({ "op": "role.bind", "uid": other }));
}

#[test]
fn a_scoped_caller_writes_no_shared_state_and_places_only_beside_its_task() {
    let kb = Kb::new();
    let a = add(&kb.op, "task a");
    let (_, coord) = grant(&kb.op, "coordinator", Some(&a), "c");
    let c = kb.as_token(&coord);
    for shared in [
        json!({ "op": "lease.take", "name": "land:jkb", "holder": "x 1", "displace": "q 2" }),
        json!({ "op": "removal.add", "removal": { "worktree": "/w/b", "repo_root": "/r",
                "branch": "b", "uid": a, "recorded_at": 0, "accept_dirty": true,
                "delete_branch": true } }),
    ] {
        let e = refused(&c, shared);
        assert!(e.message.contains("no one task owns"), "{e:?}");
    }
    // Only where its own task is: never a review round's namespace, its own or another's.
    let e = refused(
        &c,
        json!({ "op": "task.add", "text": "late !p3", "under": a,
                "home": "repos/p/codereviews/r1/nit" }),
    );
    assert!(e.message.contains("only where that task is"), "{e:?}");
    let e = refused(
        &c,
        json!({ "op": "task.add", "text": "x +repos/p/codereviews/r2", "under": a }),
    );
    assert!(e.message.contains("only where that task is"), "{e:?}");
    ok(
        &c,
        json!({ "op": "task.add", "text": "a subtask", "under": a }),
    );
    let e = refused(
        &c,
        json!({ "op": "task.place", "uid": a, "ns": "repos/p/codereviews/r1/must-fix" }),
    );
    assert!(e.message.contains("only where that task is"), "{e:?}");
}

#[test]
fn a_refused_first_op_leaves_the_worker_unbound_and_a_label_is_not_the_credential() {
    let kb = Kb::new();
    let a = add(&kb.op, "task a");
    let b_task = add(&kb.op, "task b");
    let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        json!({ "op": "role.map", "agent_type": "reviewer", "role": "reviewer" }),
    );
    let ticket = match ok(
        &kb.as_token(&container),
        json!({ "op": "attest.mint", "session": "s", "agent_id": "r1",
                "agent_type": "reviewer", "tool_use_id": "t" }),
    ) {
        Response::Ticket { token } => token,
        other => panic!("{other:?}"),
    };
    let rev = kb.as_token(&ticket);
    // Admitted — so bound — then refused by the op itself.
    let e = call(
        &rev,
        json!({ "op": "workflow.fire", "uid": a, "event": "no_such_event" }),
    )
    .unwrap_err();
    assert_ne!(e.code, ErrorCode::Forbidden, "{e:?}");
    match ok(&rev, json!({ "op": "role.whoami" })) {
        Response::WhoAmI { whoami } => assert_eq!(whoami.task, None, "the binding was undone"),
        other => panic!("{other:?}"),
    }
    ok(&rev, json!({ "op": "role.bind", "uid": b_task }));

    // A grant the operator labelled `container` is not the container credential.
    let (_, labelled) = grant(&kb.op, "implementer", Some(&a), "container");
    let e = refused(
        &kb.as_token(&labelled),
        json!({ "op": "attest.mint", "session": "s", "tool_use_id": "t2" }),
    );
    assert!(e.message.contains("container's own credential"), "{e:?}");
}

#[test]
fn a_session_holds_a_bounded_number_of_live_tickets() {
    let kb = Kb::new();
    let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    let hook = kb.as_token(&container);
    let mint = |session: &str, i: usize| {
        call(
            &hook,
            json!({ "op": "attest.mint", "session": session, "tool_use_id": format!("t{i}") }),
        )
    };
    for i in 0..super::MAX_SESSION_TICKETS {
        mint("greedy", i).unwrap();
    }
    let e = mint("greedy", usize::MAX).unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy, "{e:?}");
    mint("another", 0).expect("another session is not held to it");
    // Releasing makes room again.
    ok(
        &hook,
        json!({ "op": "attest.release", "session": "greedy", "tool_use_id": "t0" }),
    );
    mint("greedy", usize::MAX).unwrap();
}

/// An attested subagent's FIRST write binds it, and is held to the scope that binding makes: placing
/// its task into another task's review round is refused even then.
#[test]
fn a_first_write_that_binds_is_held_to_the_scope_it_binds() {
    let kb = Kb::new();
    let a = add(&kb.op, "task a");
    let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        json!({ "op": "role.map", "agent_type": "implementer", "role": "implementer" }),
    );
    let ticket = match ok(
        &kb.as_token(&container),
        json!({ "op": "attest.mint", "session": "s", "agent_id": "i1",
                "agent_type": "implementer", "tool_use_id": "t" }),
    ) {
        Response::Ticket { token } => token,
        other => panic!("{other:?}"),
    };
    let e = refused(
        &kb.as_token(&ticket),
        json!({ "op": "task.place", "uid": a, "ns": "repos/p/codereviews/other/must-fix" }),
    );
    assert!(e.message.contains("only where that task is"), "{e:?}");
}

/// Every call of one attested subagent takes the same lock — two of its tickets included — so a
/// binding its failed call undoes cannot be one a concurrent call of it relied on. The main session
/// takes none, and a stopped subagent's lock goes with it.
#[test]
fn one_subagent_s_calls_share_one_lock_until_it_stops() {
    let kb = Kb::new();
    let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    let hook = kb.as_token(&container);
    let mint = |agent: Option<&str>, tool: &str| match ok(
        &hook,
        json!({ "op": "attest.mint", "session": "s", "agent_id": agent, "tool_use_id": tool }),
    ) {
        Response::Ticket { token } => token,
        other => panic!("{other:?}"),
    };
    let (t1, t2, main) = (
        mint(Some("a1"), "x1"),
        mint(Some("a1"), "x2"),
        mint(None, "x3"),
    );
    let l1 = kb.tickets.agent_lock(&t1).unwrap().unwrap();
    let l2 = kb.tickets.agent_lock(&t2).unwrap().unwrap();
    assert!(
        Arc::ptr_eq(&l1, &l2),
        "one lock per subagent, whatever the ticket"
    );
    assert!(kb.tickets.agent_lock(&main).unwrap().is_none());
    ok(
        &hook,
        json!({ "op": "attest.release", "session": "s", "agent_id": "a1" }),
    );
    let t3 = mint(Some("a1"), "x4");
    let l3 = kb.tickets.agent_lock(&t3).unwrap().unwrap();
    assert!(!Arc::ptr_eq(&l1, &l3), "released with the subagent");
}

/// A subagent's stop records its end even when its tickets cannot be released: the end is its own
/// step, taken before the release, so a ticket-store error (the only one `Tickets::release` returns)
/// cannot leave a finished subagent counted as running. The op still reports the release's error.
#[test]
fn a_subagent_s_stop_records_its_end_when_its_tickets_cannot_be_released() {
    let kb = Kb::new();
    let store = Arc::clone(&kb.tickets);
    // Poison the ticket store: a thread panics holding its lock.
    let _ = std::thread::spawn(move || {
        let _held = store.live.lock();
        panic!("poisoning the ticket store");
    })
    .join();
    assert!(kb.tickets.release("s1", Some("ag1"), None).is_err());

    let e = call(
        &kb.op,
        json!({ "op": "attest.release", "session": "s1", "agent_id": "ag1" }),
    )
    .expect_err("the release's error is the op's");
    assert_eq!(e.code, ErrorCode::Internal, "{e:?}");
    let ends = kb
        .db
        .read(|c| jkb_core::claude_session::subagent_ends(c, "s1"))
        .unwrap();
    assert!(ends.contains_key("ag1"), "the end was recorded: {ends:?}");
}

/// And the other way round: a stop whose end cannot be recorded still releases the subagent's
/// tickets, so a stopped subagent's tickets never stay live.
#[test]
fn a_subagent_s_stop_releases_its_tickets_when_its_end_cannot_be_recorded() {
    let kb = Kb::new();
    // Not a session id the registry takes (a `.`), so `subagent_ended` refuses it.
    let session = "not.a.session";
    let tok = kb
        .tickets
        .mint(ticket(
            session,
            Some("ag1"),
            None,
            "x1",
            Some(DIGEST_A),
            std::time::Instant::now(),
        ))
        .unwrap();
    assert!(kb.tickets.get(&tok).unwrap().is_some());

    call(
        &kb.op,
        json!({ "op": "attest.release", "session": session, "agent_id": "ag1" }),
    )
    .expect_err("the end's error is the op's");
    assert!(
        kb.tickets.get(&tok).unwrap().is_none(),
        "the ticket was released"
    );
}

/// A call of an attested subagent waits while another call of the same subagent holds its lock — the
/// serialization the binding undo relies on, pinned by watching a call wait.
#[test]
fn a_subagent_s_call_waits_for_its_other_call() {
    let kb = Kb::new();
    let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        json!({ "op": "role.map", "agent_type": "reviewer", "role": "reviewer" }),
    );
    let ticket = match ok(
        &kb.as_token(&container),
        json!({ "op": "attest.mint", "session": "s", "agent_id": "a1",
                "agent_type": "reviewer", "tool_use_id": "t" }),
    ) {
        Response::Ticket { token } => token,
        other => panic!("{other:?}"),
    };
    let lock = kb.tickets.agent_lock(&ticket).unwrap().unwrap();
    let held = lock.lock().unwrap();
    let backend = kb.as_token(&ticket);
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let r = call(&backend, json!({ "op": "kb.ls" }));
        let _ = tx.send(r.is_ok());
    });
    assert!(
        rx.recv_timeout(std::time::Duration::from_millis(300))
            .is_err(),
        "the call ran while the subagent's other call held its lock"
    );
    drop(held);
    assert_eq!(
        rx.recv_timeout(std::time::Duration::from_secs(10)),
        Ok(true)
    );
    worker.join().unwrap();
}

/// The lock map does not outgrow the subagents holding live tickets.
#[test]
fn the_subagent_lock_map_is_bounded_by_live_subagents() {
    let kb = Kb::new();
    let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    let hook = kb.as_token(&container);
    let n = 2 * super::MAX_SESSION_TICKETS + 20;
    for i in 0..n {
        let session = format!("s{i}");
        let token = match ok(
            &hook,
            json!({ "op": "attest.mint", "session": session, "agent_id": "a", "tool_use_id": "t" }),
        ) {
            Response::Ticket { token } => token,
            other => panic!("{other:?}"),
        };
        drop(kb.tickets.agent_lock(&token).unwrap());
        // Its ticket released per tool call, as PostToolUse does, leaving the lock entry behind.
        ok(
            &hook,
            json!({ "op": "attest.release", "session": session, "tool_use_id": "t" }),
        );
    }
    assert!(
        kb.tickets.agent_locks() <= 2 * super::MAX_SESSION_TICKETS + 1,
        "{} locks for no live subagent",
        kb.tickets.agent_locks()
    );
}

/// A task whose workflow is parked at `landed` is not landed again by anyone but the operator, even
/// under a strategy whose `lands` toggle names the coordinator and with the task reopened — and the
/// workflow says the operator's `reopen` is next.
#[test]
fn a_parked_workflow_is_landed_again_only_after_the_operator_reopens_it() {
    let kb = Kb::new();
    let a = add_in_repo(&kb.op, "task a");
    // Unscoped, as the container's own credential is: settling a task revokes grants scoped to it.
    let (_, token) = grant(&kb.op, "coordinator", None, "coord");
    let c = kb.as_token(&token);
    ok(
        &kb.op,
        json!({ "op": "workflow.set", "uid": a, "strategy": "autonomous" }),
    );
    ok(
        &kb.op,
        json!({ "op": "workflow.fire", "uid": a, "event": "override", "to": "landable",
                "reason": "reviewed" }),
    );
    // Really landed, then the task put back to work: its workflow stays parked at `landed`.
    ok(
        &kb.op,
        json!({ "op": "task.set", "uid": a, "status": "in_progress" }),
    );
    let landed = json!({ "op": "task.landed", "uid": a,
                         "landed": { "repo": "r", "branch": "b", "onto": "o", "head": LANDED_HEAD } });
    match ok(&kb.op, landed.clone()) {
        Response::Landing { landing } => assert!(landing.moved, "{landing:?}"),
        other => panic!("{other:?}"),
    }
    // The queue re-running the branch is told the task landed, not that it is held.
    match ok(&c, landed.clone()) {
        Response::Landing { landing } => assert!(landing.refusal.is_none(), "{landing:?}"),
        other => panic!("{other:?}"),
    }
    // Nor new commits on the same branch: that is new work.
    let e = refused(
        &c,
        json!({ "op": "task.landed", "uid": a,
                "landed": { "repo": "r", "branch": "b", "onto": "o", "head": "ffff" } }),
    );
    assert!(e.message.contains("parked at `landed`"), "{e:?}");
    // Not a landing somewhere else, though: that records a landing it never had.
    let e = refused(
        &c,
        json!({ "op": "task.landed", "uid": a,
                "landed": { "repo": "r", "branch": "b", "onto": "elsewhere", "head": LANDED_HEAD } }),
    );
    assert!(e.message.contains("parked at `landed`"), "{e:?}");
    ok(
        &kb.op,
        json!({ "op": "task.set", "uid": a, "status": "open" }),
    );
    // The coordinator picks the task back up and lands it again: refused, the workflow is parked.
    ok(
        &c,
        json!({ "op": "task.set", "uid": a, "status": "in_progress" }),
    );
    let e = refused(&c, landed.clone());
    assert!(e.message.contains("parked at `landed`"), "{e:?}");
    match ok(&kb.op, json!({ "op": "workflow.show", "uid": a })) {
        Response::Workflow { workflow } => {
            assert_eq!(workflow.next_role, "operator");
            assert!(
                workflow.next_step.contains("reopen"),
                "{}",
                workflow.next_step
            );
        }
        other => panic!("{other:?}"),
    }
    // The operator reopens it; the coordinator's strategy then lets it land, once reviewed.
    ok(
        &kb.op,
        json!({ "op": "workflow.fire", "uid": a, "event": "reopen" }),
    );
    approve(&kb.op, &a, LANDED_HEAD);
    if let Err(e) = call(&c, landed) {
        assert_ne!(e.code, ErrorCode::Forbidden, "{e:?}");
    }
}

/// A caller held to a review finding lives inside the round, and still places nothing there: not a
/// subtask beside its finding, not a mirror of it into the round.
#[test]
fn a_caller_held_to_a_finding_places_nothing_in_its_round() {
    let kb = Kb::new();
    crate::test_repo::know(&kb.db, &["p"]);
    let filed = match ok(
        &kb.op,
        json!({ "op": "task.review_file", "run": { "reviewers": 1, "returned": 1 },
                "ns": "repos/p/codereviews/r7",
                "findings": [{ "severity": "must-fix", "summary": "bad" }] }),
    ) {
        Response::ReviewFiled { filed } => filed,
        other => panic!("{other:?}"),
    };
    let finding = filed.uids[0].clone();
    let (_, token) = grant(&kb.op, "implementer", Some(&finding), "impl");
    let c = kb.as_token(&token);
    let e = refused(
        &c,
        json!({ "op": "task.add", "text": "x !p0", "under": finding }),
    );
    assert!(e.message.contains("never in a review round"), "{e:?}");
    let e = refused(
        &c,
        json!({ "op": "task.place", "uid": finding, "ns": "repos/p/codereviews/r7/nit" }),
    );
    assert!(e.message.contains("never in a review round"), "{e:?}");
}

/// A subtask of something inside a review round, asked for by a caller held to a task outside it,
/// lives at the caller's own task's home — the nearest place it may write — rather than being refused.
/// The round is in the repository the tasks are filed in (`t`, the test checkout's): a task lives in
/// the repository of the step it is filed under.
#[test]
fn a_subtask_under_a_round_homes_at_the_callers_own_task() {
    let kb = Kb::new();
    crate::test_repo::know(&kb.db, &["t"]);
    ok(
        &kb.op,
        json!({ "op": "task.review_file", "run": { "reviewers": 1, "returned": 1 },
                "ns": "repos/t/codereviews/r8",
                "findings": [{ "severity": "nit", "summary": "meh" }] }),
    );
    let (task, home) = match ok(&kb.op, json!({ "op": "task.add", "text": "own task" })) {
        Response::Added { added } => (added.uid, added.home),
        other => panic!("{other:?}"),
    };
    assert!(!home.contains("codereviews"), "{home}");
    let inside = match ok(
        &kb.op,
        json!({ "op": "task.add", "text": "inside", "under": task,
                "home": "repos/t/codereviews/r8/nit" }),
    ) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    let (_, token) = grant(&kb.op, "implementer", Some(&task), "impl");
    let c = kb.as_token(&token);
    match ok(
        &c,
        json!({ "op": "task.add", "text": "follow-up", "under": inside }),
    ) {
        Response::Added { added } => assert_eq!(added.home, home),
        other => panic!("{other:?}"),
    }
}

/// A round `/review-log` mounted and nobody has recorded yet is neither filed nor recorded, and is
/// still a review round: a worker held to one of its findings places nothing there, or the recording
/// would later snapshot that line as the round's.
#[test]
fn an_unrecorded_mounted_round_is_still_a_review_round() {
    let kb = Kb::new();
    crate::test_repo::know(&kb.db, &["p"]);
    let finding = match ok(
        &kb.op,
        json!({ "op": "task.add", "text": "mounted finding !p1",
                "home": "repos/p/codereviews/m1/must-fix" }),
    ) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    let (_, token) = grant(&kb.op, "implementer", Some(&finding), "impl");
    let c = kb.as_token(&token);
    let e = refused(
        &c,
        json!({ "op": "task.add", "text": "x !p0", "under": finding }),
    );
    assert!(e.message.contains("never in a review round"), "{e:?}");
    let e = refused(
        &c,
        json!({ "op": "task.place", "uid": finding, "ns": "repos/p/codereviews/m1/nit" }),
    );
    assert!(e.message.contains("never in a review round"), "{e:?}");
    // Nor through the round's `tasks/` mirror, even where the finding is placed there too.
    ok(
        &kb.op,
        json!({ "op": "task.place", "uid": finding, "ns": "tasks/p/codereviews/m1/must-fix" }),
    );
    let e = refused(
        &c,
        json!({ "op": "task.add", "text": "y !p0", "under": finding,
                "home": "tasks/p/codereviews/m1/must-fix" }),
    );
    assert!(e.message.contains("never in a review round"), "{e:?}");
}

/// A task whose workflow is parked at `cancelled` is not landed by ticking it `done` first: only a
/// repeat of a live landing gets past a parked workflow (review round 6).
#[test]
fn a_cancelled_workflow_is_not_landed_by_ticking_it_done() {
    let kb = Kb::new();
    let a = add_in_repo(&kb.op, "task a");
    let (_, token) = grant(&kb.op, "coordinator", None, "coord");
    let c = kb.as_token(&token);
    ok(
        &kb.op,
        json!({ "op": "workflow.set", "uid": a, "strategy": "autonomous" }),
    );
    ok(
        &kb.op,
        json!({ "op": "task.set", "uid": a, "status": "cancelled" }),
    );
    ok(&kb.op, json!({ "op": "workflow.observe", "uid": a }));
    ok(&c, json!({ "op": "task.set", "uid": a, "status": "done" }));
    let e = refused(
        &c,
        json!({ "op": "task.landed", "uid": a,
                "landed": { "repo": "r", "branch": "b", "onto": "o", "head": LANDED_HEAD } }),
    );
    assert!(e.message.contains("parked at `cancelled`"), "{e:?}");
}

/// A live landing is not proof a workflow is parked at `landed`: one parked at `cancelled` that the
/// operator then landed keeps its phase and gains a live landing, and a repeat of that landing is still
/// the operator's to allow (review round 7). (A landing the guard held keeps the workflow from parking
/// at `cancelled` at all: `observed_cancelled` needs no live landing.)
#[test]
fn a_live_landing_is_not_repeated_past_a_cancelled_workflow() {
    let kb = Kb::new();
    let a = add_in_repo(&kb.op, "task a");
    let (_, token) = grant(&kb.op, "coordinator", None, "coord");
    let c = kb.as_token(&token);
    ok(
        &kb.op,
        json!({ "op": "workflow.set", "uid": a, "strategy": "autonomous" }),
    );
    ok(
        &kb.op,
        json!({ "op": "task.set", "uid": a, "status": "cancelled" }),
    );
    ok(&kb.op, json!({ "op": "workflow.observe", "uid": a }));
    ok(
        &kb.op,
        json!({ "op": "task.set", "uid": a, "status": "in_progress" }),
    );
    let landed = json!({ "op": "task.landed", "uid": a,
                         "landed": { "repo": "r", "branch": "b", "onto": "o", "head": LANDED_HEAD } });
    match ok(&kb.op, landed.clone()) {
        Response::Landing { landing } => assert!(landing.moved, "{landing:?}"),
        other => panic!("{other:?}"),
    }
    match ok(&kb.op, json!({ "op": "workflow.show", "uid": a })) {
        Response::Workflow { workflow } => assert_eq!(workflow.phase, "cancelled"),
        other => panic!("{other:?}"),
    }
    let e = refused(&c, landed);
    assert!(e.message.contains("parked at `cancelled`"), "{e:?}");
}

/// A grant its minter may no longer grant is listed only with the revoked ones, and marked there: it
/// never authenticates, and the operator should see which to revoke (review rounds 6–7).
#[test]
fn a_grant_no_longer_grantable_is_marked_in_the_full_listing() {
    let kb = Kb::new();
    let a = add(&kb.op, "task a");
    let (_, coord) = grant(&kb.op, "coordinator", None, "coord");
    let (id, _) = grant(&kb.as_token(&coord), "implementer", Some(&a), "w");
    // As a build from before the table was tightened minted it.
    kb.db
        .write_txn("test", move |c, _| {
            c.execute(
                "UPDATE role_grants SET role = 'reviewer' WHERE id = ?1",
                [id],
            )?;
            Ok(())
        })
        .unwrap();
    let listed = |all: bool| match ok(&kb.op, json!({ "op": "role.list", "all": all })) {
        Response::Grants { listing } => listing.grants,
        other => panic!("{other:?}"),
    };
    assert!(!listed(false).iter().any(|g| g.id == id));
    let stale = listed(true)
        .into_iter()
        .find(|g| g.id == id)
        .expect("listed");
    assert!(!stale.grantable, "{stale:?}");
    assert!(listed(true)
        .iter()
        .filter(|g| g.id != id)
        .all(|g| g.grantable));
}

/// `task.move` is granted as `task.place` is — the same permission, held to the moved task — and a
/// scoped caller is held to the new parent too, as `task.add --under` is: a subtask moved under an
/// unrelated task would hold that task off the frontier and its land gate.
#[test]
fn task_move_is_granted_as_task_place_and_held_to_the_parent_s_scope() {
    let parse = |r: serde_json::Value| -> crate::Request { serde_json::from_value(r).unwrap() };
    let place = parse(json!({ "op": "task.place", "uid": "u", "ns": "n" }));
    let moved = parse(json!({ "op": "task.move", "uid": "u", "under": "p" }));
    assert_eq!(moved.permission(), place.permission());
    assert_eq!(moved.target(), place.target());

    let kb = Kb::new();
    let a = add(&kb.op, "task a");
    let unrelated = add(&kb.op, "unrelated");
    let under_a = |text: &str| match ok(
        &kb.op,
        json!({ "op": "task.add", "text": text, "under": a }),
    ) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    let (sub, sibling) = (under_a("sub"), under_a("sibling"));
    let (_, token) = grant(&kb.op, "coordinator", Some(&a), "coord");
    let c = kb.as_token(&token);

    let e = refused(
        &c,
        json!({ "op": "task.move", "uid": sub, "under": unrelated }),
    );
    assert!(
        e.message.contains("moves tasks only under that task"),
        "{e:?}"
    );
    match ok(
        &c,
        json!({ "op": "task.move", "uid": sub, "under": sibling }),
    ) {
        Response::TaskMoved { moved } => assert!(moved.moved, "{moved:?}"),
        other => panic!("{other:?}"),
    }
    let e = refused(
        &c,
        json!({ "op": "task.move", "uid": unrelated, "under": a }),
    );
    assert!(e.message.contains("scoped to another task"), "{e:?}");
    let (_, rev) = grant(&kb.op, "reviewer", Some(&a), "rev-1");
    refused(
        &kb.as_token(&rev),
        json!({ "op": "task.move", "uid": sub, "under": a }),
    );
}

/// `task.move_many` is classed as `task.move` is, and a scoped caller is held to its scope for every
/// task it names — not only the first, which is all admission sees — and for the parent.
#[test]
fn move_many_refuses_a_scoped_caller_outside_its_task() {
    let parse = |r: serde_json::Value| -> crate::Request { serde_json::from_value(r).unwrap() };
    let one = parse(json!({ "op": "task.move", "uid": "u", "under": "p" }));
    let many = parse(json!({ "op": "task.move_many", "uids": ["u", "v"], "under": "p" }));
    assert_eq!(many.permission(), one.permission());
    assert_eq!(many.target(), one.target());

    let kb = Kb::new();
    let a = add(&kb.op, "task a");
    let unrelated = add(&kb.op, "unrelated");
    let under_a = |text: &str| match ok(
        &kb.op,
        json!({ "op": "task.add", "text": text, "under": a }),
    ) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    let (sub, sibling, third) = (under_a("sub"), under_a("sibling"), under_a("third"));
    let (_, token) = grant(&kb.op, "coordinator", Some(&a), "coord");
    let c = kb.as_token(&token);

    // The second task is outside the scope: the whole batch is refused, naming it.
    let e = refused(
        &c,
        json!({ "op": "task.move_many", "uids": [sub, unrelated], "under": sibling }),
    );
    assert!(e.message.starts_with(&unrelated), "{e:?}");
    assert!(e.message.contains("moves only that task"), "{e:?}");
    // A parent outside the scope.
    let e = refused(
        &c,
        json!({ "op": "task.move_many", "uids": [sub], "under": unrelated }),
    );
    assert!(
        e.message.contains("moves tasks only under that task"),
        "{e:?}"
    );
    match ok(
        &c,
        json!({ "op": "task.move_many", "uids": [sub, third], "under": sibling }),
    ) {
        Response::TasksMoved { moved } => {
            assert_eq!(moved.moves.len(), 2);
            assert!(moved.moves.iter().all(|m| m.moved.moved), "{moved:?}");
        }
        other => panic!("{other:?}"),
    }
}

/// An attested subagent's first write binds it to the task that write names; a `task.move` first
/// would bind it to the moved task and then refuse every parent outside it. Refused up front, with
/// how to bind, and the subagent left unbound.
#[test]
fn an_attested_subagent_s_first_write_cannot_be_a_move() {
    let kb = Kb::new();
    let a = add(&kb.op, "task a");
    let under_a = |text: &str| match ok(
        &kb.op,
        json!({ "op": "task.add", "text": text, "under": a }),
    ) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    let (sub, sibling) = (under_a("sub"), under_a("sibling"));
    let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        json!({ "op": "role.map", "agent_type": "implementer", "role": "implementer" }),
    );
    let hook = kb.as_token(&container);
    let ticket = |tool: &str| match ok(
        &hook,
        json!({ "op": "attest.mint", "session": "s1", "agent_id": "ag1",
                "agent_type": "implementer", "tool_use_id": tool }),
    ) {
        Response::Ticket { token } => kb.as_token(&token),
        other => panic!("{other:?}"),
    };
    let e = refused(
        &ticket("tool-1"),
        json!({ "op": "task.move", "uid": sub, "under": sibling }),
    );
    assert!(e.message.contains("jkb role attach <uid>"), "{e:?}");
    // Still unbound: it binds to `a` and then moves within it.
    ok(&ticket("tool-2"), json!({ "op": "role.bind", "uid": a }));
    match ok(
        &ticket("tool-3"),
        json!({ "op": "task.move", "uid": sub, "under": sibling }),
    ) {
        Response::TaskMoved { moved } => assert!(moved.moved, "{moved:?}"),
        other => panic!("{other:?}"),
    }
}

/// The swarm reviewer's verdict is what lets a coordinator land: a clean round recorded against the
/// exact head, or the operator's waiver of it — never the coordinator's say-so, through any of the
/// three landing ops (the swarm coordinator's prompt was the only thing that held it before).
#[test]
fn a_coordinator_lands_only_a_head_a_reviewer_approved() {
    let kb = Kb::new();
    let a = add_in_repo(&kb.op, "task a");
    let (_, token) = grant(&kb.op, "coordinator", None, "coord");
    let c = kb.as_token(&token);
    ok(
        &kb.op,
        json!({ "op": "workflow.set", "uid": a, "strategy": "autonomous" }),
    );
    ok(
        &kb.op,
        json!({ "op": "task.set", "uid": a, "status": "in_progress" }),
    );
    let landing = |op: &str, head: Option<&str>| json!({ "op": op, "uid": a, "landed": { "repo": "r", "branch": "b", "onto": "o", "head": head } });
    for op in ["task.land_check", "task.landed", "task.land"] {
        let e = refused(&c, landing(op, Some(LANDED_HEAD)));
        assert!(
            e.message.contains("No review has been recorded"),
            "{op}: {e:?}"
        );
    }
    // A round with a must-fix is no approval, even of the very head.
    ok(
        &kb.op,
        json!({ "op": "task.tag", "uid": a, "facet_value": "repo=r", "mode": "set" }),
    );
    ok(
        &kb.op,
        json!({ "op": "task.tag", "uid": a, "facet_value": "branch=b", "mode": "set" }),
    );
    ok(
        &kb.op,
        json!({ "op": "task.review_file", "run": { "reviewers": 1, "returned": 1 },
                "ns": "repos/t/codereviews/m1",
                "findings": [{ "severity": "must-fix", "summary": "a bug", "file": "x.rs" }] }),
    );
    ok(
        &kb.op,
        json!({ "op": "task.review_record", "repo": "r", "branch": "b", "sha": LANDED_HEAD,
                "findings": "repos/t/codereviews/m1" }),
    );
    let e = refused(&c, landing("task.landed", Some(LANDED_HEAD)));
    assert!(e.message.contains("must-fix"), "{e:?}");
    // The coordinator closes the finding, as CLOSING FINDINGS has it.
    let finding = match ok(
        &kb.op,
        json!({ "op": "task.review_findings", "namespaces": ["repos/t/codereviews/m1"] }),
    ) {
        Response::ReviewFindings { findings } => findings.open_must_fix[0].uid.clone(),
        other => panic!("{other:?}"),
    };
    ok(
        &c,
        json!({ "op": "task.set", "uid": finding, "status": "done" }),
    );
    // Fixed, but the fix is unreviewed: the newest round still found a must-fix.
    let e = refused(&c, landing("task.landed", Some(LANDED_HEAD)));
    assert!(e.message.contains("newest review round"), "{e:?}");
    // A clean round of another head approves that head, not this one, nor an unnamed one.
    approve(&kb.op, &a, OTHER_HEAD);
    let e = refused(&c, landing("task.landed", Some(LANDED_HEAD)));
    assert!(
        e.message.contains("no reviewer saw the commits since"),
        "{e:?}"
    );
    let e = refused(&c, landing("task.landed", None));
    assert!(e.message.contains("could not be named"), "{e:?}");
    // The operator's waiver passes exactly the head it names.
    ok(
        &kb.op,
        json!({ "op": "task.review_waive", "uid": a, "sha": LANDED_HEAD }),
    );
    match ok(&c, landing("task.land_check", Some(LANDED_HEAD))) {
        Response::LandAdmitted {} => {}
        other => panic!("{other:?}"),
    }
    match ok(&c, landing("task.landed", Some(OTHER_HEAD))) {
        Response::Landing { landing } => assert!(landing.moved, "{landing:?}"),
        other => panic!("{other:?}"),
    }
}

/// A task a coordinator may land: strategy `autonomous`, in progress, in repository `r` on branch
/// `b`, with a clean review round of head `LANDED_HEAD`; and the coordinator's backend.
fn landable_by_a_coordinator(kb: &Kb) -> (String, LocalBackend) {
    let a = add_in_repo(&kb.op, "task a");
    ok(
        &kb.op,
        json!({ "op": "workflow.set", "uid": a, "strategy": "autonomous" }),
    );
    ok(
        &kb.op,
        json!({ "op": "task.set", "uid": a, "status": "in_progress" }),
    );
    approve(&kb.op, &a, LANDED_HEAD);
    let (_, token) = grant(&kb.op, "coordinator", None, "coord");
    (a, kb.as_token(&token))
}

const LANDING_OPS: [&str; 3] = ["task.land_check", "task.land", "task.landed"];

fn landing_of(op: &str, uid: &str, onto: &str, bypass: &serde_json::Value) -> serde_json::Value {
    json!({ "op": op, "uid": uid,
            "landed": { "repo": "r", "branch": "b", "onto": onto, "head": LANDED_HEAD, "bypass": bypass } })
}

/// Every `jkb task land` switch that skips a check is the operator's alone, refused at the one
/// dispatch on each landing op and named in the refusal; the same landing without it is admitted, and
/// the operator lands with every switch set.
#[test]
fn a_landing_past_a_check_is_the_operators_alone() {
    let switches = [
        ("no_gate", "--no-gate"),
        ("no_review", "--no-review"),
        ("gate_on_host", "--gate-on-host"),
        ("inline_gate", "--gate"),
    ];
    for op in LANDING_OPS {
        let kb = Kb::new();
        let (a, c) = landable_by_a_coordinator(&kb);
        for (field, flag) in switches {
            let e = refused(&c, landing_of(op, &a, "stage-1", &json!({ field: true })));
            assert!(
                e.message
                    .contains(&format!("`{op}` refused: {flag} is the operator's alone")),
                "{op} {field}: {e:?}"
            );
        }
        let all: serde_json::Map<_, _> = switches
            .iter()
            .map(|(field, _)| ((*field).to_owned(), json!(true)))
            .collect();
        let e = refused(&c, landing_of(op, &a, "stage-1", &json!(all)));
        assert!(
            e.message
                .contains("--no-gate, --no-review, --gate-on-host, --gate are the operator's"),
            "{op}: {e:?}"
        );
        // The control: the same landing, stating no switch.
        ok(&c, landing_of(op, &a, "stage-1", &json!({})));
    }
    for op in LANDING_OPS {
        let kb = Kb::new();
        let (a, _) = landable_by_a_coordinator(&kb);
        let all: serde_json::Map<_, _> = switches
            .iter()
            .map(|(field, _)| ((*field).to_owned(), json!(true)))
            .collect();
        ok(&kb.op, landing_of(op, &a, "stage-1", &json!(all)));
    }
    // `--break-lock` and `--gate-on-host` each call an op of their own before anything moves, and
    // both ops are the operator's.
    let kb = Kb::new();
    let (a, c) = landable_by_a_coordinator(&kb);
    for ask in [
        json!({ "op": "lease.break", "name": "land:r" }),
        json!({ "op": "task.ran_on_host", "uid": a, "sha": LANDED_HEAD }),
    ] {
        refused(&c, ask.clone());
        ok(&kb.op, ask);
    }
}

/// A landing onto a default trunk, in any case, or onto a branch the operator protected is the
/// operator's alone, on each landing op and on a repeat of the operator's own landing; a staging
/// branch is admitted. A task naming no repository is refused too: its protected set cannot be read.
#[test]
fn a_landing_onto_a_protected_branch_is_the_operators_alone() {
    let none = json!({});
    for op in LANDING_OPS {
        let kb = Kb::new();
        let (a, c) = landable_by_a_coordinator(&kb);
        crate::test_repo::know(&kb.db, &["r"]);
        ok(
            &kb.op,
            json!({ "op": "repo.protect", "repo": "r", "branch": "release" }),
        );
        for onto in ["main", "Main", "develop", "release", "Release"] {
            let e = refused(&c, landing_of(op, &a, onto, &none));
            assert!(
                e.message
                    .contains(&format!("`{op}` refused: `{onto}` is protected in r")),
                "{op} onto {onto}: {e:?}"
            );
        }
        ok(&c, landing_of(op, &a, "stage-1", &none));
    }
    for op in LANDING_OPS {
        let kb = Kb::new();
        let (a, c) = landable_by_a_coordinator(&kb);
        ok(&kb.op, landing_of(op, &a, "main", &none));
        if op == "task.landed" {
            // The merge queue's repeat of a landing onto trunk is still the operator's.
            let e = refused(&c, landing_of(op, &a, "main", &none));
            assert!(e.message.contains("is protected in r"), "{e:?}");
        }
    }
    // A task naming no repository: refused to the coordinator, whatever the target.
    let kb = Kb::new();
    let (a, c) = landable_by_a_coordinator(&kb);
    ok(
        &kb.op,
        json!({ "op": "task.tag", "uid": a, "facet_value": "repo=r", "mode": "rm" }),
    );
    for op in LANDING_OPS {
        let e = refused(&c, landing_of(op, &a, "stage-1", &none));
        assert!(
            e.message.contains("the task names no repository"),
            "{op}: {e:?}"
        );
    }
    ok(&kb.op, landing_of("task.land_check", &a, "stage-1", &none));
}

/// A landing that found no gate goes ungated as `--no-gate` does, and is the operator's alone too.
#[test]
fn a_landing_with_no_gate_found_is_the_operators_alone() {
    for op in LANDING_OPS {
        let kb = Kb::new();
        let (a, c) = landable_by_a_coordinator(&kb);
        let ungated = json!({ "no_gate_found": true });
        let e = refused(&c, landing_of(op, &a, "stage-1", &ungated));
        assert!(
            e.message.contains(&format!(
                "`{op}` refused: no gate was given, stored or detected"
            )),
            "{op}: {e:?}"
        );
        ok(&kb.op, landing_of(op, &a, "stage-1", &ungated));
    }
}

/// A target spelled as anything but a plain local branch name is refused at the dispatch, as
/// `staging.land` refuses it: `refs/heads/main` is `main`, and must not slip past the trunk check.
#[test]
fn a_landing_target_is_a_plain_branch_name() {
    let none = json!({});
    for op in LANDING_OPS {
        let kb = Kb::new();
        let (a, c) = landable_by_a_coordinator(&kb);
        for onto in [
            "refs/heads/main",
            "heads/main",
            "origin/main",
            "HEAD",
            "x.lock",
        ] {
            let e = refused(&c, landing_of(op, &a, onto, &none));
            assert!(
                e.message.contains(&format!("`{op}` refused: `{onto}`")),
                "{op} onto {onto}: {e:?}"
            );
        }
    }
}

/// The protected set is read for the repository the landing is made in, which the client states,
/// and not only from the task's `repo=` tags, which any writer of the task may change: a
/// coordinator retagging its task does not open a branch the operator protected where it lands.
#[test]
fn a_landing_is_held_to_the_repository_it_is_made_in() {
    let none = json!({});
    let in_repo = |op: &str, uid: &str, onto: &str, repo: Option<&str>| {
        json!({ "op": op, "uid": uid,
                "landed": { "repo": repo, "branch": "b", "onto": onto, "head": LANDED_HEAD } })
    };
    for op in LANDING_OPS {
        let kb = Kb::new();
        let (a, c) = landable_by_a_coordinator(&kb);
        crate::test_repo::know(&kb.db, &["r"]);
        ok(
            &kb.op,
            json!({ "op": "repo.protect", "repo": "r", "branch": "release" }),
        );
        let e = refused(&c, landing_of(op, &a, "release", &none));
        assert!(e.message.contains("is protected in r"), "{op}: {e:?}");
        // Retagged away from `r`, and landed from `r`'s checkout: still refused.
        ok(
            &c,
            json!({ "op": "task.tag", "uid": a, "facet_value": "repo=elsewhere", "mode": "set" }),
        );
        let e = refused(&c, in_repo(op, &a, "release", Some("r")));
        assert!(
            e.message.contains(
                "the landing is made in r, and the task names elsewhere (`repo=`); only the \
                 operator lands a task in a repository it does not name"
            ),
            "{op}: {e:?}"
        );
        // Tagged with both: the protected set of each is read.
        ok(
            &c,
            json!({ "op": "task.tag", "uid": a, "facet_value": "repo=r", "mode": "add" }),
        );
        let e = refused(&c, in_repo(op, &a, "release", Some("elsewhere")));
        assert!(e.message.contains("is protected in r"), "{op}: {e:?}");
        // A landing key the task does not name, onto an unprotected branch: refused all the same.
        let e = refused(&c, in_repo(op, &a, "stage-1", Some("other")));
        assert!(
            e.message.contains("the landing is made in other"),
            "{op}: {e:?}"
        );
        // A client too old to state its repository fails closed.
        let e = refused(&c, in_repo(op, &a, "stage-1", None));
        assert!(
            e.message
                .contains("the landing does not say which repository it is made in"),
            "{op}: {e:?}"
        );
        // The control, and the operator, who is held to none of it.
        ok(&c, in_repo("task.land_check", &a, "stage-1", Some("r")));
        ok(&kb.op, in_repo(op, &a, "release", None));
    }
}

/// A repository key is one repository in every ASCII case — the host's filesystem is
/// case-insensitive, so `R` is the `r` checkout — and is resolved once, through
/// `protected::resolve_repo`, for the landing and for each `repo=` tag: spelled `R`, it still reads
/// `r`'s protected branches (review round 2), and `JKB` tagged with `jkb` stated is the same
/// repository. A key that is not one plain ASCII name, or that two registered repositories match,
/// is refused.
#[test]
fn a_repository_key_is_one_repository_in_any_case() {
    let none = json!({});
    let in_repo = |op: &str, uid: &str, onto: &str, repo: &str| {
        json!({ "op": op, "uid": uid,
                "landed": { "repo": repo, "branch": "b", "onto": onto, "head": LANDED_HEAD } })
    };
    let tag = |b: &LocalBackend, uid: &str, repo: &str| {
        ok(
            b,
            json!({ "op": "task.tag", "uid": uid, "facet_value": format!("repo={repo}"),
                    "mode": "set" }),
        );
    };
    for op in LANDING_OPS {
        let kb = Kb::new();
        let (a, c) = landable_by_a_coordinator(&kb);
        crate::test_repo::know(&kb.db, &["r"]);
        ok(
            &kb.op,
            json!({ "op": "repo.protect", "repo": "r", "branch": "release" }),
        );
        // Retagged `R` and landed from the `R` spelling of the checkout: still `r`'s `release`.
        tag(&c, &a, "R");
        for stated in ["R", "r"] {
            let e = refused(&c, in_repo(op, &a, "release", stated));
            assert!(
                e.message
                    .contains(&format!("`{op}` refused: `release` is protected in r")),
                "{op} stated {stated}: {e:?}"
            );
        }
        tag(&c, &a, "r");
        let e = refused(&c, in_repo(op, &a, "Release", "R"));
        assert!(e.message.contains("is protected in r"), "{op}: {e:?}");
    }
    // `JKB` and `jkb` are one repository, tagged one way and stated the other.
    for (tagged, stated) in [("JKB", "jkb"), ("jkb", "JKB")] {
        let kb = Kb::new();
        let (a, c) = landable_by_a_coordinator(&kb);
        crate::test_repo::know(&kb.db, &["jkb"]);
        tag(&kb.op, &a, tagged);
        ok(&c, in_repo("task.land_check", &a, "stage-1", stated));
        ok(
            &kb.op,
            json!({ "op": "repo.protect", "repo": stated, "branch": "stage-1" }),
        );
        let e = refused(&c, in_repo("task.land_check", &a, "stage-1", stated));
        assert!(e.message.contains("is protected in jkb"), "{e:?}");
    }
    // Not one plain ASCII name, stated or tagged: refused, never folded.
    for bad in ["jkb\u{212a}", "ｊｋｂ", "j\u{301}kb", "a b", ".."] {
        let kb = Kb::new();
        let (a, c) = landable_by_a_coordinator(&kb);
        let e = refused(&c, in_repo("task.land_check", &a, "stage-1", bad));
        assert!(
            e.message.contains("is not a repository key"),
            "{bad:?}: {e:?}"
        );
        // Tagged so, with the registered key stated.
        tag(&kb.op, &a, bad);
        let e = refused(&c, landing_of("task.land_check", &a, "stage-1", &none));
        assert!(
            e.message.contains("is not a repository key"),
            "{bad:?}: {e:?}"
        );
    }
    // Two registered repositories differing only by case: ambiguous, refused.
    let kb = Kb::new();
    let (a, c) = landable_by_a_coordinator(&kb);
    crate::test_repo::know(&kb.db, &["r", "R"]);
    for op in LANDING_OPS {
        let e = refused(&c, landing_of(op, &a, "stage-1", &none));
        assert!(e.message.contains("is ambiguous"), "{op}: {e:?}");
    }
    ok(&kb.op, landing_of("task.land_check", &a, "stage-1", &none));
}

/// The branch is the unit of review: a swarm reviewer records its round against the group's lead
/// alone, and the group's other tasks land on it — but not a task on another branch, nor one in
/// another repository on a branch of the same name.
#[test]
fn a_round_on_the_lead_approves_every_task_on_its_branch() {
    let kb = Kb::new();
    let (_, token) = grant(&kb.op, "coordinator", None, "coord");
    let c = kb.as_token(&token);
    let lead = add(&kb.op, "lead");
    approve(&kb.op, &lead, LANDED_HEAD);
    let task = |text: &str, repo: &str, branch: &str| {
        let uid = add(&kb.op, text);
        for (tag, mode) in [("repo=", repo), ("branch=", branch)] {
            ok(
                &kb.op,
                json!({ "op": "task.tag", "uid": uid, "facet_value": format!("{tag}{mode}"),
                        "mode": "set" }),
            );
        }
        for json in [
            json!({ "op": "workflow.set", "uid": uid, "strategy": "autonomous" }),
            json!({ "op": "task.set", "uid": uid, "status": "in_progress" }),
        ] {
            ok(&kb.op, json);
        }
        uid
    };
    // Tagged after the round was recorded, so no round names it: what a scoped reviewer leaves.
    let sibling = task("sibling", "r", "b");
    let elsewhere = task("another branch", "r", "other");
    let other_repo = task("same name, other repo", "q", "b");
    let landing = |uid: &str, repo: &str| {
        json!({ "op": "task.landed", "uid": uid,
                "landed": { "repo": repo, "branch": "b", "onto": "o", "head": LANDED_HEAD } })
    };
    match ok(&c, landing(&sibling, "r")) {
        Response::Landing { landing } => assert!(landing.moved, "{landing:?}"),
        other => panic!("{other:?}"),
    }
    let e = refused(&c, landing(&elsewhere, "r"));
    assert!(e.message.contains("No review has been recorded"), "{e:?}");
    let e = refused(&c, landing(&other_repo, "q"));
    assert!(e.message.contains("No review has been recorded"), "{e:?}");
}

/// The operator is not held to a reviewer: the waiver is theirs.
#[test]
fn the_operator_is_not_held_to_a_reviewer() {
    let kb = Kb::new();
    let a = add(&kb.op, "task a");
    ok(
        &kb.op,
        json!({ "op": "task.set", "uid": a, "status": "in_progress" }),
    );
    match ok(
        &kb.op,
        json!({ "op": "task.landed", "uid": a,
                "landed": { "repo": "r", "branch": "b", "onto": "o", "head": LANDED_HEAD } }),
    ) {
        Response::Landing { landing } => assert!(landing.moved, "{landing:?}"),
        other => panic!("{other:?}"),
    }
}

/// Test 15: a caller held to one task adds under it when it is planned; under its own task left
/// loose by a build before the guard, the core refusal says to plan that task first.
#[test]
fn a_scoped_caller_adds_under_its_planned_task_and_not_under_its_loose_one() {
    let kb = Kb::new();
    let planned = add(&kb.op, "planned");
    let (_, token) = grant(&kb.op, "coordinator", Some(&planned), "c");
    ok(
        &kb.as_token(&token),
        json!({ "op": "task.add", "text": "a subtask", "under": planned }),
    );

    let loose = add(&kb.op, "loose");
    let uid = loose.clone();
    kb.db
        .write_txn("t", move |c, m| {
            let id = jkb_core::item::id_for_uid(c, &uid)?.unwrap();
            let step = jkb_core::containment::parent(c, id)?.unwrap();
            jkb_core::edge::unlink(c, m, step, id, jkb_types::EdgeType::ParentOf)?;
            jkb_core::containment::uncontain(c, m, id).map(|_| ())
        })
        .unwrap();
    let (_, token) = grant(&kb.op, "coordinator", Some(&loose), "d");
    let e = call(
        &kb.as_token(&token),
        json!({ "op": "task.add", "text": "a subtask", "under": loose }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(
        e.message
            .contains(&format!("jkb task move {loose} --under <sprint>")),
        "{e:?}"
    );
}

/// A repo's triage step is never in a worker's scope, whether or not it exists yet: a caller held to
/// one task, or an attested subagent, is refused `--under step:inbox@<repo>` as it would be under an
/// existing step outside its task, and no Open work tree is built for it. Without the guard in
/// `authorize`, the on-demand creation would let a worker build the tree and file into it.
#[test]
fn a_worker_cannot_build_a_triage_step_by_filing_under_it() {
    let kb = Kb::new();
    crate::test_repo::know(&kb.db, &["app"]);
    let a = add(&kb.op, "task a");
    let sub = match ok(
        &kb.op,
        json!({ "op": "task.add", "text": "sub", "under": a }),
    ) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    // Homed beside its task, so the home is admitted and the step is all that is judged.
    let stray = json!({ "op": "task.add", "text": "stray", "under": "step:inbox@app",
                        "home": "tasks/repos/t/inbox" });
    let absent = || {
        let found = kb
            .db
            .read(|c| jkb_core::item::id_for_uid(c, "design:open-work@app"))
            .unwrap();
        assert!(found.is_none(), "a worker built the triage tree");
    };

    let (_, coord) = grant(&kb.op, "coordinator", Some(&a), "c");
    let scoped = kb.as_token(&coord);
    let e = refused(&scoped, stray.clone());
    assert!(
        e.message
            .contains("is scoped to another task, and `step:inbox@app` is not it"),
        "{e:?}"
    );
    absent();
    // A move under it is held to the scope too, and its refusal rolls back the tree it resolved.
    let e = refused(
        &scoped,
        json!({ "op": "task.move", "uid": sub, "under": "step:inbox@app" }),
    );
    assert!(
        e.message.contains("moves tasks only under that task"),
        "{e:?}"
    );
    absent();

    let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        json!({ "op": "role.map", "agent_type": "implementer", "role": "implementer" }),
    );
    let ticket = match ok(
        &kb.as_token(&container),
        json!({ "op": "attest.mint", "session": "s1", "agent_id": "ag1",
                "agent_type": "implementer", "tool_use_id": "tool-1" }),
    ) {
        Response::Ticket { token } => token,
        other => panic!("{other:?}"),
    };
    let e = refused(&kb.as_token(&ticket), stray);
    assert!(e.message.contains("`step:inbox@app` is not it"), "{e:?}");
    absent();

    // The operator reaches the op, and gets the tree.
    ok(
        &kb.op,
        json!({ "op": "task.add", "text": "filed", "under": "step:inbox@app" }),
    );
    assert!(kb
        .db
        .read(|c| jkb_core::item::id_for_uid(c, "design:open-work@app"))
        .unwrap()
        .is_some());
}

/// An attested subagent not yet bound binds to a task and nothing else. Its first task-targeted write
/// binds it to what it names, and its scope is then everything contained under that, so a binding to
/// the triage step, its plan or its design — or to any plan step — put every task beneath in its
/// scope. Each is refused, by `role.bind` and by `task.add --under`, and the worker is left unbound.
#[test]
fn an_unbound_subagent_binds_to_a_task_and_nothing_else() {
    let kb = Kb::new();
    crate::test_repo::know(&kb.db, &["app"]);
    // The operator files under the triage step, so the Open work tree exists, with a task in it.
    let inboxed = match ok(
        &kb.op,
        json!({ "op": "task.add", "text": "filed", "under": "step:inbox@app" }),
    ) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    // An ordinary design with a plan of one step, and a task under that step.
    let (design, plan, step) = kb
        .db
        .write_txn("t", |c, m| {
            let d = jkb_core::design::create(
                c,
                m,
                "app",
                "Real",
                "Build it.",
                &jkb_core::design::Author::operator(),
            )?
            .uid;
            let p = jkb_core::plan::create(c, m, &d, "Real", &["one".to_owned()])?;
            Ok((d, p.uid.clone(), p.steps[0].uid.clone()))
        })
        .unwrap();
    let stepped = match ok(
        &kb.op,
        json!({ "op": "task.add", "text": "stepped", "under": step }),
    ) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };

    let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        json!({ "op": "role.map", "agent_type": "implementer", "role": "implementer" }),
    );
    let ticket = match ok(
        &kb.as_token(&container),
        json!({ "op": "attest.mint", "session": "s1", "agent_id": "ag1",
                "agent_type": "implementer", "tool_use_id": "tool-1" }),
    ) {
        Response::Ticket { token } => token,
        other => panic!("{other:?}"),
    };
    let worker = kb.as_token(&ticket);
    let unbound = |what: &str| match ok(&worker, json!({ "op": "role.whoami" })) {
        Response::WhoAmI { whoami } => assert_eq!(whoami.task, None, "bound to {what}"),
        other => panic!("{other:?}"),
    };

    for target in [
        "step:inbox@app".to_owned(),
        "plan:open-work@app".to_owned(),
        "design:open-work@app".to_owned(),
        step.clone(),
        plan,
        design,
    ] {
        let e = refused(&worker, json!({ "op": "role.bind", "uid": target }));
        assert!(
            e.message.contains("binds to a task only") || e.message.contains("is not it"),
            "{target}: {e:?}"
        );
        unbound(&target);
        // Homed beside its parent's tasks, so the parent is all that is judged.
        refused(
            &worker,
            json!({ "op": "task.add", "text": "stray", "under": target,
                    "home": "tasks/repos/t/inbox" }),
        );
        unbound(&target);
    }
    // Bound to a task of its own, the tasks under those containers are outside its reach.
    let own = add(&kb.op, "its own");
    ok(&worker, json!({ "op": "role.bind", "uid": own }));
    for other in [inboxed, stepped] {
        refused(
            &worker,
            json!({ "op": "task.set", "uid": other, "priority": 1 }),
        );
    }
}

// -------------------------------------------------------------------------------------------
// Parked tickets: a denied call's ticket waits for its retry
// -------------------------------------------------------------------------------------------

const DIGEST_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DIGEST_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// A ticket as `mint_ticket` builds one, minted at `at`.
fn ticket(
    session: &str,
    agent: Option<&str>,
    agent_type: Option<&str>,
    tool: &str,
    digest: Option<&str>,
    at: std::time::Instant,
) -> super::Ticket {
    super::Ticket {
        session: session.to_owned(),
        agent_id: agent.map(str::to_owned),
        agent_type: agent_type.map(str::to_owned),
        tool_use_id: tool.to_owned(),
        minted_by: 1,
        command_digest: digest.map(str::to_owned),
        minted_at: at,
        minted_seq: 0,
    }
}

fn mins(n: u64) -> std::time::Duration {
    std::time::Duration::from_secs(60 * n)
}

/// The hook's view, over the op: a container credential, and mint/park through it.
struct Hook {
    kb: Kb,
    hook: LocalBackend,
}

impl Hook {
    fn new() -> Self {
        let kb = Kb::new();
        ok(
            &kb.op,
            json!({ "op": "role.map", "agent_type": "reviewer", "role": "reviewer" }),
        );
        let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
            Response::Granted { token, .. } => token,
            other => panic!("{other:?}"),
        };
        let hook = kb.as_token(&container);
        Self { kb, hook }
    }

    fn mint(
        &self,
        agent: Option<&str>,
        agent_type: Option<&str>,
        tool: &str,
        digest: &str,
    ) -> String {
        self.mint_in("s1", agent, agent_type, tool, digest)
    }

    fn mint_in(
        &self,
        session: &str,
        agent: Option<&str>,
        agent_type: Option<&str>,
        tool: &str,
        digest: &str,
    ) -> String {
        match ok(
            &self.hook,
            json!({ "op": "attest.mint", "session": session, "agent_id": agent,
                    "agent_type": agent_type, "tool_use_id": tool, "command_digest": digest }),
        ) {
            Response::Ticket { token } => token,
            other => panic!("{other:?}"),
        }
    }

    fn park(&self, tool: &str) -> usize {
        match ok(
            &self.hook,
            json!({ "op": "attest.park", "session": "s1", "tool_use_id": tool }),
        ) {
            Response::TicketsReleased { count } => count,
            other => panic!("{other:?}"),
        }
    }

    fn authenticates(&self, token: &str) -> bool {
        call(&self.kb.as_token(token), json!({ "op": "kb.ls" })).is_ok()
    }
}

#[test]
fn a_parked_ticket_authenticates_nothing_and_unlocks_no_subagent() {
    let h = Hook::new();
    let t = h.mint(Some("ag1"), Some("reviewer"), "tool-1", DIGEST_A);
    assert!(h.authenticates(&t));
    assert_eq!(h.park("tool-1"), 1);
    assert_eq!(h.kb.tickets.get(&t).unwrap(), None);
    assert!(!h.kb.tickets.contains(&t));
    assert!(h.kb.tickets.agent_lock(&t).unwrap().is_none());
    let e = call(&h.kb.as_token(&t), json!({ "op": "kb.ls" })).unwrap_err();
    assert_eq!(e.code, ErrorCode::Unauthorized, "{e:?}");
    // Parking a call with no live ticket parks nothing.
    assert_eq!(h.park("tool-1"), 0);
    assert_eq!(h.park("never-minted"), 0);
}

#[test]
fn the_retry_of_a_denied_call_gets_its_parked_ticket_back() {
    let h = Hook::new();
    let t = h.mint(Some("ag1"), Some("reviewer"), "tool-1", DIGEST_A);
    h.park("tool-1");
    let again = h.mint(Some("ag1"), Some("reviewer"), "tool-2", DIGEST_A);
    assert_eq!(
        again, t,
        "the same token, so the retried line is the granted text"
    );
    assert!(h.authenticates(&again));
    assert_eq!(h.kb.tickets.get(&t).unwrap().unwrap().tool_use_id, "tool-2");
    // Rebound to the new call: released by ITS id, not the denied one's.
    match ok(
        &h.hook,
        json!({ "op": "attest.release", "session": "s1", "tool_use_id": "tool-1" }),
    ) {
        Response::TicketsReleased { count } => assert_eq!(count, 0),
        other => panic!("{other:?}"),
    }
    assert!(h.authenticates(&t));
    match ok(
        &h.hook,
        json!({ "op": "attest.release", "session": "s1", "tool_use_id": "tool-2" }),
    ) {
        Response::TicketsReleased { count } => assert_eq!(count, 1),
        other => panic!("{other:?}"),
    }
    assert!(!h.authenticates(&t));
}

#[test]
fn a_parked_ticket_goes_only_to_the_same_agent_and_command() {
    let h = Hook::new();
    let t = h.mint(Some("ag1"), Some("reviewer"), "tool-1", DIGEST_A);
    h.park("tool-1");
    for (i, (session, agent, agent_type, digest)) in [
        ("s2", Some("ag1"), Some("reviewer"), DIGEST_A),
        ("s1", Some("ag2"), Some("reviewer"), DIGEST_A),
        ("s1", None, Some("reviewer"), DIGEST_A),
        ("s1", Some("ag1"), Some("implementer"), DIGEST_A),
        ("s1", Some("ag1"), None, DIGEST_A),
        ("s1", Some("ag1"), Some("reviewer"), DIGEST_B),
    ]
    .into_iter()
    .enumerate()
    {
        let other = h.mint_in(session, agent, agent_type, &format!("other-{i}"), digest);
        assert_ne!(other, t, "{session} {agent:?} {agent_type:?} {digest}");
        assert!(!h.kb.tickets.contains(&t), "still parked");
    }
    // A mint with no digest — an older hook — is never handed one either.
    let plain = match ok(
        &h.hook,
        json!({ "op": "attest.mint", "session": "s1", "agent_id": "ag1",
                "agent_type": "reviewer", "tool_use_id": "plain" }),
    ) {
        Response::Ticket { token } => token,
        other => panic!("{other:?}"),
    };
    assert_ne!(plain, t);
    // And the parked one is still there for its real retry.
    assert_eq!(h.mint(Some("ag1"), Some("reviewer"), "tool-9", DIGEST_A), t);
}

#[test]
fn without_a_park_identical_calls_get_distinct_tickets() {
    let h = Hook::new();
    let a = h.mint(Some("ag1"), Some("reviewer"), "tool-1", DIGEST_A);
    let b = h.mint(Some("ag1"), Some("reviewer"), "tool-2", DIGEST_A);
    assert_ne!(a, b, "a live ticket is never handed out twice");
    assert!(h.authenticates(&a) && h.authenticates(&b));
}

#[test]
fn a_release_by_session_agent_or_call_removes_parked_tickets() {
    let h = Hook::new();
    let release = |r: serde_json::Value| match ok(&h.hook, r) {
        Response::TicketsReleased { count } => count,
        other => panic!("{other:?}"),
    };
    let by_agent = h.mint(Some("ag1"), Some("reviewer"), "tool-1", DIGEST_A);
    h.park("tool-1");
    assert_eq!(
        release(json!({ "op": "attest.release", "session": "s1", "agent_id": "ag1" })),
        1
    );
    assert_ne!(
        h.mint(Some("ag1"), Some("reviewer"), "tool-2", DIGEST_A),
        by_agent
    );

    let by_session = h.mint(None, None, "tool-3", DIGEST_B);
    h.park("tool-3");
    assert_eq!(
        release(json!({ "op": "attest.release", "session": "s1" })),
        2,
        "the parked main-session ticket and the live one minted above"
    );
    assert_ne!(h.mint(None, None, "tool-4", DIGEST_B), by_session);

    let by_call = h.mint(None, None, "tool-5", DIGEST_A);
    h.park("tool-5");
    assert_eq!(
        release(json!({ "op": "attest.release", "session": "s1", "tool_use_id": "tool-5" })),
        1
    );
    assert_ne!(h.mint(None, None, "tool-6", DIGEST_A), by_call);
}

#[test]
fn a_parked_ticket_expires_after_the_parked_backstop() {
    let tickets = Tickets::default();
    let t0 = std::time::Instant::now();
    let tok = tickets
        .mint(ticket("s", None, None, "x1", Some(DIGEST_A), t0))
        .unwrap();
    assert_eq!(tickets.park_at("s", "x1", t0 + mins(1)).unwrap(), 1);
    // Past the live backstop, still parked: a retry 30 minutes on gets it back.
    let later = t0 + mins(31);
    assert_eq!(
        tickets
            .mint(ticket("s", None, None, "x2", Some(DIGEST_A), later))
            .unwrap(),
        tok
    );
    assert_eq!(tickets.park_at("s", "x2", later).unwrap(), 1);
    // Past PARKED_BACKSTOP from its last park, it is gone.
    let gone = later + super::PARKED_BACKSTOP;
    assert_ne!(
        tickets
            .mint(ticket("s", None, None, "x3", Some(DIGEST_A), gone))
            .unwrap(),
        tok
    );
}

/// A denied call whose mint the hook retried holds one ticket per attempt that minted, all parked
/// at one instant; its retry is handed back the one minted LAST — the token the hook put on the
/// denied line, which the operator's grant names — every time, not whichever a `HashMap` yields.
#[test]
fn a_denied_call_s_retry_gets_its_last_minted_ticket_back() {
    for _ in 0..32 {
        let tickets = Tickets::default();
        let t0 = std::time::Instant::now();
        // Three attempts of tool call x1, minted at one instant: the first two went unanswered.
        let tokens: Vec<String> = (0..3)
            .map(|_| {
                tickets
                    .mint(ticket("s", None, None, "x1", Some(DIGEST_A), t0))
                    .unwrap()
            })
            .collect();
        assert_eq!(tickets.park_at("s", "x1", t0).unwrap(), 3);
        assert_eq!(
            tickets
                .mint(ticket("s", None, None, "x2", Some(DIGEST_A), t0))
                .unwrap(),
            tokens[2]
        );
    }
}

/// The trap the design names: a rebound ticket keeps the expiry-queue entry of the call it was first
/// minted for, and that entry must not expire it at the OLD deadline.
#[test]
fn a_rebound_ticket_outlives_its_stale_expiry_entry() {
    let tickets = Tickets::default();
    let t0 = std::time::Instant::now();
    let tok = tickets
        .mint(ticket("s", None, None, "x1", Some(DIGEST_A), t0))
        .unwrap();
    tickets.park_at("s", "x1", t0 + mins(1)).unwrap();
    let rebound = t0 + mins(5);
    assert_eq!(
        tickets
            .mint(ticket("s", None, None, "x2", Some(DIGEST_A), rebound))
            .unwrap(),
        tok
    );
    // Past the first mint's deadline, inside the rebind's: still live.
    let t = tickets
        .get_at(&tok, t0 + super::TICKET_BACKSTOP + mins(1))
        .unwrap();
    assert_eq!(t.map(|t| t.tool_use_id), Some("x2".to_owned()));
    // Past the rebind's own deadline: gone.
    assert_eq!(
        tickets
            .get_at(&tok, rebound + super::TICKET_BACKSTOP)
            .unwrap(),
        None
    );
}

/// The same trap for the parked queue: a ticket parked, retried and parked again waits the full
/// backstop from its LAST park.
#[test]
fn a_reparked_ticket_outlives_its_stale_parked_entry() {
    let tickets = Tickets::default();
    let t0 = std::time::Instant::now();
    let tok = tickets
        .mint(ticket("s", None, None, "x1", Some(DIGEST_A), t0))
        .unwrap();
    tickets.park_at("s", "x1", t0).unwrap();
    let retry = t0 + mins(10);
    tickets
        .mint(ticket("s", None, None, "x2", Some(DIGEST_A), retry))
        .unwrap();
    tickets.park_at("s", "x2", retry).unwrap();
    let after_first = t0 + super::PARKED_BACKSTOP + mins(1);
    assert_eq!(
        tickets
            .mint(ticket("s", None, None, "x3", Some(DIGEST_A), after_first))
            .unwrap(),
        tok
    );
}

#[test]
fn a_session_s_parked_tickets_are_capped_oldest_first() {
    let tickets = Tickets::default();
    let t0 = std::time::Instant::now();
    let digest = |i: usize| format!("{i:064x}");
    let mut tokens = Vec::new();
    for i in 0..=super::MAX_SESSION_PARKED {
        let at = t0 + std::time::Duration::from_secs(i as u64);
        let tool = format!("x{i}");
        tokens.push(
            tickets
                .mint(ticket("s", None, None, &tool, Some(&digest(i)), at))
                .unwrap(),
        );
        tickets.park_at("s", &tool, at).unwrap();
    }
    let at = t0 + mins(2);
    // The oldest was evicted: its retry gets a fresh ticket.
    assert_ne!(
        tickets
            .mint(ticket("s", None, None, "r0", Some(&digest(0)), at))
            .unwrap(),
        tokens[0]
    );
    // The rest are still parked.
    assert_eq!(
        tickets
            .mint(ticket("s", None, None, "r1", Some(&digest(1)), at))
            .unwrap(),
        tokens[1]
    );
    // Another session is not held to this one's cap.
    tickets
        .mint(ticket("other", None, None, "o", Some(DIGEST_A), at))
        .unwrap();
    assert_eq!(tickets.park_at("other", "o", at).unwrap(), 1);
}

#[test]
fn only_the_container_credential_parks() {
    let h = Hook::new();
    let t = h.mint(None, None, "tool-1", DIGEST_A);
    // Not a ticket — not even the main session's own.
    refused(
        &h.kb.as_token(&t),
        json!({ "op": "attest.park", "session": "s1", "tool_use_id": "tool-1" }),
    );
    // Not another coordinator grant.
    let (_, other) = grant(&h.kb.op, "coordinator", None, "someone");
    refused(
        &h.kb.as_token(&other),
        json!({ "op": "attest.park", "session": "s1", "tool_use_id": "tool-1" }),
    );
    assert!(h.authenticates(&t), "nothing was parked");
}

#[test]
fn a_malformed_command_digest_is_refused() {
    let h = Hook::new();
    for bad in ["", "abc", &"A".repeat(64), &"g".repeat(64), &"a".repeat(65)] {
        let e = call(
            &h.hook,
            json!({ "op": "attest.mint", "session": "s1", "tool_use_id": "t",
                    "command_digest": bad }),
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::Invalid, "{bad}: {e:?}");
    }
}

/// `jkb task work` cancels its checkout's pending removals — and, with none, still probes for a sweep
/// in flight — so a worker held to one task must be able to call `removal.cancel_task` for that task. It
/// names the task, so the scope check holds it there, and its callee holds every record to it: a
/// record naming another task is skipped, never cancelled.
#[test]
fn a_worker_held_to_one_task_cancels_only_that_tasks_removals() {
    let kb = Kb::new();
    let a = add(&kb.op, "task a");
    let b_task = add(&kb.op, "task b");
    let (_, implementer) = grant(&kb.op, "implementer", Some(&a), "i");
    let w = kb.as_token(&implementer);
    let record = |uid: &str| match ok(
        &kb.op,
        json!({ "op": "removal.add", "removal": { "worktree": "/w/s", "repo_root": "/r",
                "branch": "b", "uid": uid, "recorded_at": 0 } }),
    ) {
        Response::RemovalAdded { id } => id,
        other => panic!("{other:?}"),
    };
    let cancel = |b: &LocalBackend, uid: &str, ids: &[i64]| match ok(
        b,
        json!({ "op": "removal.cancel_task", "uid": uid, "ids": ids }),
    ) {
        Response::RemovalsCancelled { cancelled } => cancelled,
        other => panic!("{other:?}"),
    };
    let mine = record(&a);
    let theirs = record(&b_task);

    // A sweep in flight refuses the empty probe, and a batch, and names its holder.
    ok(
        &kb.op,
        json!({ "op": "lease.take", "name": "removal-sweep", "holder": "host:h 1" }),
    );
    for ids in [&[][..], &[mine][..]] {
        let c = cancel(&w, &a, ids);
        assert_eq!(
            (c.cancelled, c.sweep_holder.as_deref()),
            (0, Some("host:h")),
            "{ids:?}"
        );
    }
    ok(
        &kb.op,
        json!({ "op": "lease.release", "name": "removal-sweep", "holder": "host:h 1" }),
    );
    let c = cancel(&w, &a, &[]);
    assert_eq!((c.cancelled, c.sweep_holder, c.skipped), (0, None, vec![]));

    // Its own task's record is cancelled; another task's is skipped and named, and left.
    let c = cancel(&w, &a, &[mine, theirs]);
    assert_eq!(
        (c.cancelled, c.sweep_holder, c.skipped),
        (1, None, vec![theirs])
    );

    // Naming another task is the scope check's refusal, with or without records.
    for ids in [&[][..], &[theirs][..]] {
        let e = refused(
            &w,
            json!({ "op": "removal.cancel_task", "uid": b_task, "ids": ids }),
        );
        assert!(e.message.contains("scoped to another task"), "{e:?}");
    }
    // A task that does not exist names no scope to judge, so it is not found, never unscoped.
    let e = call(
        &w,
        json!({ "op": "removal.cancel_task", "uid": "task:nope", "ids": [theirs] }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound, "{e:?}");

    // The operator is held to nothing: any record it names is cancelled, whichever task it records.
    let c = cancel(&kb.op, &a, &[theirs]);
    assert_eq!((c.cancelled, c.skipped), (1, vec![]));
    match ok(&kb.op, json!({ "op": "removal.list" })) {
        Response::Removals { records, .. } => assert!(records.is_empty(), "{records:?}"),
        other => panic!("{other:?}"),
    }
}

/// An attested subagent not yet bound is held to one task as well: its cancel binds it to the task it
/// names, and from then on another task's record is skipped. Naming a task that does not exist binds
/// nothing and so is not found — it must never run as an unscoped cancel.
#[test]
fn an_unbound_attested_worker_cancels_as_one_held_to_its_task() {
    let kb = Kb::new();
    let a = add(&kb.op, "task a");
    let b_task = add(&kb.op, "task b");
    let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        json!({ "op": "role.map", "agent_type": "jkb-implementer", "role": "implementer" }),
    );
    let ticket = match ok(
        &kb.as_token(&container),
        json!({ "op": "attest.mint", "session": "s", "agent_id": "i1",
                "agent_type": "jkb-implementer", "tool_use_id": "t" }),
    ) {
        Response::Ticket { token } => token,
        other => panic!("{other:?}"),
    };
    let w = kb.as_token(&ticket);
    let theirs = match ok(
        &kb.op,
        json!({ "op": "removal.add", "removal": { "worktree": "/w/s", "repo_root": "/r",
                "branch": "b", "uid": b_task, "recorded_at": 0 } }),
    ) {
        Response::RemovalAdded { id } => id,
        other => panic!("{other:?}"),
    };
    let e = call(
        &w,
        json!({ "op": "removal.cancel_task", "uid": "task:nope", "ids": [theirs] }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound, "{e:?}");
    match ok(
        &w,
        json!({ "op": "removal.cancel_task", "uid": a, "ids": [theirs] }),
    ) {
        Response::RemovalsCancelled { cancelled } => {
            assert_eq!((cancelled.cancelled, cancelled.skipped), (0, vec![theirs]));
        }
        other => panic!("{other:?}"),
    }
    match ok(&w, json!({ "op": "role.whoami" })) {
        Response::WhoAmI { whoami } => assert_eq!(whoami.task.as_deref(), Some(a.as_str())),
        other => panic!("{other:?}"),
    }
}

/// The record a worker's cancel is held to is judged by the `uid` the record carries — trusted only
/// while no worker can write one. Were `removal.add` a task's op, a worker could record a removal of
/// another task's checkout under its own uid, and then cancel it.
#[test]
fn a_removal_record_is_shared_state_no_worker_writes() {
    let add = crate::Request::RemovalAdd {
        removal: crate::removals::Removal {
            worktree: "/w/s".into(),
            repo_root: "/r".into(),
            branch: String::new(),
            uid: "task:a".into(),
            delete_branch: false,
            accept_dirty: false,
            recorded_at: 0,
            head: None,
            archive: None,
            archived_at: None,
        },
    };
    assert_eq!(add.target(), super::Target::Shared);
    let cancel = crate::Request::RemovalCancelTask {
        uid: "task:a".into(),
        ids: vec![],
    };
    assert_eq!(cancel.target(), super::Target::Task("task:a"));
    // The task-less op cancels any record, so it stays shared.
    let any = crate::Request::RemovalCancel { ids: vec![] };
    assert_eq!(any.target(), super::Target::Shared);
}

/// `removal.cancel` is unchanged by its task-held twin: the same wire shape (`ids`, and nothing else),
/// refused to a worker held to one task, and for the operator a cancel of any record it names. A
/// container and a host one build apart both still speak it.
#[test]
fn the_task_less_cancel_keeps_its_shape_and_is_refused_to_a_worker() {
    let kb = Kb::new();
    let a = add(&kb.op, "task a");
    let b_task = add(&kb.op, "task b");
    let (_, implementer) = grant(&kb.op, "implementer", Some(&a), "i");
    let w = kb.as_token(&implementer);
    let theirs = match ok(
        &kb.op,
        json!({ "op": "removal.add", "removal": { "worktree": "/w/s", "repo_root": "/r",
                "branch": "b", "uid": b_task, "recorded_at": 0 } }),
    ) {
        Response::RemovalAdded { id } => id,
        other => panic!("{other:?}"),
    };
    for ids in [&[][..], &[theirs][..]] {
        let e = refused(&w, json!({ "op": "removal.cancel", "ids": ids }));
        assert!(e.message.contains("no one task owns"), "{e:?}");
    }
    assert!(
        serde_json::from_value::<crate::Request>(
            json!({ "op": "removal.cancel", "uid": a, "ids": [theirs] })
        )
        .is_err(),
        "no new field"
    );
    assert_eq!(
        serde_json::to_value(crate::Request::RemovalCancel { ids: vec![theirs] }).unwrap(),
        json!({ "op": "removal.cancel", "ids": [theirs] })
    );
    match ok(&kb.op, json!({ "op": "removal.cancel", "ids": [theirs] })) {
        Response::RemovalsCancelled { cancelled } => {
            assert_eq!((cancelled.cancelled, cancelled.skipped), (1, vec![]));
        }
        other => panic!("{other:?}"),
    }
}

/// A session's name is the operator's to give: `session.rename` is refused to every other credential —
/// the container's and a coordinator's included. What the hook observes is held to whoever may vouch
/// for the session: the container credential for any, a session's own ticket for its own only.
#[test]
fn only_the_operator_renames_a_session_and_only_its_voucher_observes_it() {
    let kb = Kb::new();
    let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    let (_, coordinator) = grant(&kb.op, "coordinator", None, "c");
    let rename = json!({ "op": "session.rename", "session": "s1", "name": "Mine" });
    for token in [&container, &coordinator] {
        let e = refused(&kb.as_token(token), rename.clone());
        assert!(e.message.contains("session.rename"), "{e:?}");
    }
    assert!(matches!(ok(&kb.op, rename), Response::Applied {}));

    let hook = kb.as_token(&container);
    ok(
        &hook,
        json!({ "op": "session.observe", "session": "s1", "first_message": "hello" }),
    );
    let ticket = match ok(
        &hook,
        json!({ "op": "attest.mint", "session": "s2", "tool_use_id": "t1" }),
    ) {
        Response::Ticket { token } => token,
        other => panic!("{other:?}"),
    };
    let s2 = kb.as_token(&ticket);
    refused(
        &s2,
        json!({ "op": "session.observe", "session": "s1", "first_message": "forged" }),
    );
    ok(
        &s2,
        json!({ "op": "session.observe", "session": "s2", "claude_title": "Its own" }),
    );
    let names = |s: &'static str| {
        kb.db
            .read(move |c| jkb_core::claude_session::names::get(c, s))
            .unwrap()
    };
    let s1 = names("s1");
    assert_eq!(s1.operator.as_deref(), Some("Mine"));
    assert_eq!(s1.first_message.as_deref(), Some("hello"));
    assert_eq!(names("s2").claude_title.as_deref(), Some("Its own"));
}

/// A claim carries no strategy: with a strategy set on both sessions, a call from session s2 naming
/// s1's worktree, or a subagent bound in s1, as the owner is refused — through `task.claim`,
/// `task.start` and `task.take` alike — and no claim, by s1, s2 or s1's bound subagent, pins anything
/// to a task. A session's strategy is a grant read at each act, never written onto a task.
#[test]
#[allow(clippy::too_many_lines)] // one scenario: each claim op, from each session, in turn
fn a_claim_pins_no_session_strategy_and_never_takes_an_owner_string_it_may_not() {
    let kb = Kb::new();
    let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        json!({ "op": "role.map", "agent_type": "jkb-implementer", "role": "implementer" }),
    );
    crate::test_repo::mount(&kb.db);
    for (session, strategy) in [("s1", "autonomous"), ("s2", "coordinated")] {
        ok(
            &kb.op,
            json!({ "op": "session.strategy", "session": session, "strategy": strategy,
                    "repos": ["t"] }),
        );
    }
    let hook = kb.as_token(&container);
    let mint = |session: &str, agent: Option<&str>, tool: &str| match ok(
        &hook,
        json!({ "op": "attest.mint", "session": session, "agent_id": agent,
                "agent_type": agent.map(|_| "jkb-implementer"), "tool_use_id": tool }),
    ) {
        Response::Ticket { token } => kb.as_token(&token),
        other => panic!("{other:?}"),
    };
    let runs = |uid: &str| {
        let uid = uid.to_owned();
        kb.db
            .read(move |c| {
                let id = jkb_core::item::id_for_uid(c, &uid)?.expect("task");
                Ok(jkb_core::workflow::store::current(c, id)?.source)
            })
            .unwrap()
    };
    let s1_owner = "session:12@s1:/tmp/wt";
    let place = |branch: &str| json!({ "branch": branch, "repo": "proj", "onto": "batch" });

    // s1's subagent binds to its task with its first write.
    let bound = add(&kb.op, "bound in s1");
    let s1_agent = mint("s1", Some("ag1"), "t-1");
    ok(
        &s1_agent,
        json!({ "op": "task.set", "uid": bound, "priority": 2 }),
    );

    // s2 names s1 as the owner, four ways, and s1's bound agent once: a ticketed call's claim is its
    // own session's (a worktree claim only when s2 opened it), so each is refused, and nothing is
    // inherited.
    let s2 = mint("s2", None, "t-2");
    let claimed = add(&kb.op, "claimed");
    refused(
        &s2,
        json!({ "op": "task.claim", "uid": claimed, "owner": s1_owner }),
    );
    refused(
        &s2,
        json!({ "op": "task.claim", "uid": claimed, "owner": "claude-session:s1" }),
    );
    let started = add(&kb.op, "started");
    refused(
        &s2,
        json!({ "op": "task.start", "uid": started, "take": { "owner": s1_owner },
                "place": place("feat/started") }),
    );
    let taken = add(&kb.op, "taken");
    refused(
        &s2,
        json!({ "op": "task.take", "uid": taken, "take": { "owner": s1_owner },
                "place": place("feat/taken") }),
    );
    let as_agent = add(&kb.op, "as s1's agent");
    refused(
        &s2,
        json!({ "op": "task.claim", "uid": as_agent, "owner": "agent:ag1" }),
    );
    for uid in [&claimed, &started, &taken, &as_agent] {
        assert_eq!(runs(uid), "default:design-reviewed", "{uid}");
    }
    // s2's own claim pins nothing, and is released as its own.
    ok(
        &s2,
        json!({ "op": "task.claim", "uid": claimed, "owner": "claude-session:s2" }),
    );
    assert_eq!(runs(&claimed), "default:design-reviewed");
    ok(
        &s2,
        json!({ "op": "task.release", "uid": claimed, "owner": "claude-session:s2" }),
    );

    // s1's own main agent, and its bound subagent, pin nothing either.
    let s1 = mint("s1", None, "t-3");
    let s1_own = add(&kb.op, "s1's own");
    ok(
        &s1,
        json!({ "op": "task.claim", "uid": s1_own, "owner": "claude-session:s1" }),
    );
    assert_eq!(runs(&s1_own), "default:design-reviewed");
    let s1_started = add(&kb.op, "s1 started");
    ok(
        &s1,
        json!({ "op": "task.start", "uid": s1_started, "take": { "owner": s1_owner },
                "place": place("feat/s1_own") }),
    );
    assert_eq!(runs(&s1_started), "default:design-reviewed");
    ok(
        &s1_agent,
        json!({ "op": "task.claim", "uid": bound, "owner": "claude-session:s1:ag1" }),
    );
    assert_eq!(runs(&bound), "default:design-reviewed");
}

/// An operator backend with the container credential and the implementer type mapped, for tests
/// whose calls are attested: [`Attested::mint`] gives one tool call's backend.
struct Attested {
    kb: Kb,
    hook: LocalBackend,
}

impl Attested {
    fn new() -> Self {
        let kb = Kb::new();
        let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
            Response::Granted { token, .. } => token,
            other => panic!("{other:?}"),
        };
        ok(
            &kb.op,
            json!({ "op": "role.map", "agent_type": "jkb-implementer", "role": "implementer" }),
        );
        let hook = kb.as_token(&container);
        Self { kb, hook }
    }

    fn mint(&self, session: &str, agent: Option<&str>, tool: &str) -> LocalBackend {
        match ok(
            &self.hook,
            json!({ "op": "attest.mint", "session": session, "agent_id": agent,
                    "agent_type": agent.map(|_| "jkb-implementer"), "tool_use_id": tool }),
        ) {
            Response::Ticket { token } => self.kb.as_token(&token),
            other => panic!("{other:?}"),
        }
    }

    fn holder(&self, uid: &str) -> Option<String> {
        let uid = uid.to_owned();
        self.kb
            .db
            .read(move |c| {
                let id = jkb_core::item::id_for_uid(c, &uid)?.expect("task");
                jkb_core::claim::holder(c, id)
            })
            .unwrap()
    }
}

/// `role.whoami` names the subagent its ticket was minted for — what the agent's own scratch
/// directory is named by — and nothing for the main agent or the operator.
#[test]
fn whoami_names_the_subagent_its_ticket_was_minted_for() {
    let at = Attested::new();
    let agent_id = |b: &LocalBackend| match ok(b, json!({ "op": "role.whoami" })) {
        Response::WhoAmI { whoami } => whoami.agent_id,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        agent_id(&at.mint("sess-1", Some("ag1"), "t-1")).as_deref(),
        Some("ag1")
    );
    assert_eq!(agent_id(&at.mint("sess-1", None, "t-2")), None);
    assert_eq!(agent_id(&at.kb.op), None);
}

fn whoami_owner(b: &LocalBackend) -> Option<String> {
    match ok(b, json!({ "op": "role.whoami" })) {
        Response::WhoAmI { whoami } => whoami.owner,
        other => panic!("{other:?}"),
    }
}

/// A claim made through an attested call is owned by its Claude session — by the subagent's id within
/// it when a subagent made the call — whatever owner the caller sent: `task.claim` and
/// `task.release` refuse any other owner. `role.whoami` names the owner, so a client that was not
/// told one claims as it. The operator still names any owner.
#[test]
fn a_ticketed_claim_is_owned_by_its_claude_session_whatever_owner_it_names() {
    let at = Attested::new();
    let op = &at.kb.op;
    let main = at.mint("sess-1", None, "t-1");
    assert_eq!(
        whoami_owner(&main).as_deref(),
        Some("claude-session:sess-1")
    );
    assert_eq!(whoami_owner(op), None, "the operator names its own owner");

    // The keepalive a swarm owned its claims by, an agent id, another session: all refused.
    let a = add(op, "a");
    for owner in [
        "fdbcfccee41c:2",
        "agent:x",
        "claude-session:sess-2",
        "claude-session:sess-1:x",
        "session:12@sess-1:/tmp/wt",
    ] {
        let e = refused(
            &main,
            json!({ "op": "task.claim", "uid": a, "owner": owner }),
        );
        assert!(e.message.contains("claude-session:sess-1"), "{e:?}");
        assert_eq!(at.holder(&a), None, "{owner}");
    }
    ok(
        &main,
        json!({ "op": "task.claim", "uid": a, "owner": "claude-session:sess-1" }),
    );
    assert_eq!(at.holder(&a).as_deref(), Some("claude-session:sess-1"));
    // Its release is held to the same owner: it cannot drop another's claim by naming it.
    let other = add(op, "held by a process");
    ok(
        op,
        json!({ "op": "task.claim", "uid": other, "owner": "build-host:4242" }),
    );
    refused(
        &main,
        json!({ "op": "task.release", "uid": other, "owner": "build-host:4242" }),
    );
    assert_eq!(at.holder(&other).as_deref(), Some("build-host:4242"));
    ok(
        &main,
        json!({ "op": "task.release", "uid": a, "owner": "claude-session:sess-1" }),
    );
    assert_eq!(at.holder(&a), None);

    // A subagent's claim is its own id within the session.
    let sub = at.mint("sess-1", Some("ag-7"), "t-2");
    assert_eq!(
        whoami_owner(&sub).as_deref(),
        Some("claude-session:sess-1:ag-7")
    );
    let b = add(op, "b");
    refused(
        &sub,
        json!({ "op": "task.claim", "uid": b, "owner": "claude-session:sess-1" }),
    );
    ok(
        &sub,
        json!({ "op": "task.claim", "uid": b, "owner": "claude-session:sess-1:ag-7" }),
    );
    assert_eq!(at.holder(&b).as_deref(), Some("claude-session:sess-1:ag-7"));
}

/// The claim `task.start` and `task.take` take through an attested call is held to the ticket too:
/// its session's owner, or the `session:` worktree claim `jkb task work` takes when its opener is
/// the ticket's session — a subagent's included, whose `CLAUDE_CODE_SESSION_ID` is its parent's. A
/// worktree claim naming another session's opener, or none, is refused; `task.release` frees the
/// worktree claim it took, so `jkb task work`'s failure paths do not leak it.
#[test]
fn a_ticketed_start_or_take_claims_as_its_session_or_as_its_own_worktree_session() {
    let at = Attested::new();
    let op = &at.kb.op;
    let place = |branch: &str| json!({ "branch": branch, "repo": "proj", "onto": "batch" });
    let main = at.mint("sess-1", None, "t-1");
    let started = add(op, "started");
    for owner in ["h:9", "session:12@sess-2:/tmp/wt", "session:12:/tmp/wt"] {
        refused(
            &main,
            json!({ "op": "task.start", "uid": started, "take": { "owner": owner },
                    "place": place("feat/started") }),
        );
    }
    ok(
        &main,
        json!({ "op": "task.start", "uid": started, "take": { "owner": "claude-session:sess-1" },
                "place": place("feat/started") }),
    );
    assert_eq!(
        at.holder(&started).as_deref(),
        Some("claude-session:sess-1")
    );
    let taken = add(op, "taken");
    for owner in [
        "claude-session:sess-2",
        "agent:x",
        "h:9",
        "session:12@sess-2:/tmp/wt",
        "session:12:/tmp/wt",
    ] {
        refused(
            &main,
            json!({ "op": "task.take", "uid": taken, "take": { "owner": owner },
                    "place": place("feat/taken") }),
        );
        assert_eq!(at.holder(&taken), None, "{owner}");
    }
    ok(
        &main,
        json!({ "op": "task.take", "uid": taken, "take": { "owner": "session:12@sess-1:/tmp/wt" },
                "place": place("feat/taken") }),
    );
    assert_eq!(
        at.holder(&taken).as_deref(),
        Some("session:12@sess-1:/tmp/wt")
    );

    // A subagent's `jkb task work`: its opener is the ticket's session, and it releases what it took.
    let sub_taken = add(op, "a subagent's session");
    let sub = at.mint("sess-1", Some("ag-8"), "t-2");
    ok(
        &sub,
        json!({ "op": "task.take", "uid": sub_taken,
                "take": { "owner": "session:13@sess-1:/tmp/wt2" },
                "place": place("feat/sub") }),
    );
    assert_eq!(
        at.holder(&sub_taken).as_deref(),
        Some("session:13@sess-1:/tmp/wt2")
    );
    // Another session cannot release that worktree claim by naming it.
    let other = at.mint("sess-2", None, "t-3");
    refused(
        &other,
        json!({ "op": "task.release", "uid": sub_taken, "owner": "session:13@sess-1:/tmp/wt2" }),
    );
    assert!(at.holder(&sub_taken).is_some());
    match ok(
        &sub,
        json!({ "op": "task.release", "uid": sub_taken, "owner": "session:13@sess-1:/tmp/wt2" }),
    ) {
        Response::Released { released } => assert!(released),
        other => panic!("{other:?}"),
    }
    assert_eq!(at.holder(&sub_taken), None);
}

/// A swarm implementer's first jkb call: a `task.start` that keeps its own session's main claim. It
/// records the branch, repo and land target, binds the subagent to that task, and leaves the claim as
/// the coordinator's. The same call keeping ANOTHER session's claim is refused with nothing written,
/// and the bound subagent's start on another task of its group is refused too (it does not hop), so
/// the group's other tasks are never written by it.
#[test]
fn a_ticketed_start_keeps_only_its_own_sessions_claim_and_binds_the_subagent() {
    let at = Attested::new();
    let op = &at.kb.op;
    let place = |branch: &str| json!({ "branch": branch, "repo": "proj", "onto": "fleet/batch" });
    let main = at.mint("sess-1", None, "t-1");
    let (lead, member, theirs) = (add(op, "lead"), add(op, "member"), add(op, "theirs"));
    for uid in [&lead, &member] {
        ok(
            &main,
            json!({ "op": "task.claim", "uid": uid, "owner": "claude-session:sess-1" }),
        );
    }
    ok(
        op,
        json!({ "op": "task.claim", "uid": theirs, "owner": "claude-session:sess-2" }),
    );
    let facts = |uid: &str| {
        let uid = uid.to_owned();
        at.kb
            .db
            .read(move |c| {
                let id = jkb_core::item::id_for_uid(c, &uid)?.expect("task");
                let tags: Vec<(String, String)> = jkb_core::tag::applications_for(c, &[id])?
                    .remove(&id)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|(f, _)| f == "branch" || f == "repo")
                    .collect();
                let onto = jkb_core::transition::land_target(c, id)?;
                let bound: Vec<String> = c
                    .prepare("SELECT agent_id FROM agent_bindings WHERE item_id = ?1")?
                    .query_map([id.get()], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok((tags, onto, bound))
            })
            .unwrap()
    };

    let sub = at.mint("sess-1", Some("impl-1"), "t-2");
    match ok(
        &sub,
        json!({ "op": "task.start", "uid": lead, "keep": "claude-session:sess-1",
                "place": place("swarm-task/x") }),
    ) {
        Response::Taken { taken } => assert!(taken),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        at.holder(&lead).as_deref(),
        Some("claude-session:sess-1"),
        "the claim stays the coordinator session's"
    );
    let (tags, onto, bound) = facts(&lead);
    assert_eq!(
        tags,
        vec![
            ("branch".to_owned(), "swarm-task/x".to_owned()),
            ("repo".to_owned(), "proj".to_owned())
        ]
    );
    assert_eq!(onto.as_deref(), Some("fleet/batch"));
    assert_eq!(bound, vec!["impl-1".to_owned()], "bound by its first write");

    // Another subagent of the same session keeping a claim of another session: refused, and nothing
    // written — no facet, no land target, and no binding left by the refused call.
    let other = at.mint("sess-1", Some("impl-2"), "t-3");
    let e = refused(
        &other,
        json!({ "op": "task.start", "uid": theirs, "keep": "claude-session:sess-2",
                "place": place("swarm-task/y") }),
    );
    assert!(e.message.contains("claude-session:sess-2"), "{e:?}");
    assert_eq!(facts(&theirs), (vec![], None, vec![]));
    assert_eq!(at.holder(&theirs).as_deref(), Some("claude-session:sess-2"));

    // The bound implementer does not hop to the group's other task.
    refused(
        &sub,
        json!({ "op": "task.start", "uid": member, "keep": "claude-session:sess-1",
                "place": place("swarm-task/x") }),
    );
    assert_eq!(facts(&member), (vec![], None, vec![]));
    assert_eq!(at.holder(&member).as_deref(), Some("claude-session:sess-1"));
}

/// A swarm implementer held to its lead starts the lead's whole group in that one authorized call —
/// the members are claimed by the kept owner and placed — while its own direct start of a member is
/// still refused: the hold is unchanged, and the group is carried only by the callee.
#[test]
fn a_held_implementer_starting_its_lead_starts_the_group_but_not_a_member_directly() {
    let at = Attested::new();
    let op = &at.kb.op;
    let owner = "claude-session:sess-1"; // harness-leak: the owner an attested ticket claims as
    let place = json!({ "branch": "swarm-task/g", "repo": "proj", "onto": "fleet/batch" });
    let main = at.mint("sess-1", None, "t-1");
    let (lead, member) = (add(op, "lead"), add(op, "member"));
    for uid in [&lead, &member] {
        ok(
            op,
            json!({ "op": "task.tag", "uid": uid, "facet_value": format!("swarm-lead={lead}"),
                    "mode": "set" }),
        );
    }
    ok(
        &main,
        json!({ "op": "task.claim", "uid": lead, "owner": owner }),
    );
    let place_of = |uid: &str| {
        let uid = uid.to_owned();
        at.kb
            .db
            .read(move |c| {
                let id = jkb_core::item::id_for_uid(c, &uid)?.expect("task");
                let branch: Vec<String> = jkb_core::tag::applications(c, id)?
                    .into_iter()
                    .filter(|(f, _)| f == "branch")
                    .map(|(_, v)| v)
                    .collect();
                Ok((branch, jkb_core::transition::land_target(c, id)?))
            })
            .unwrap()
    };

    let sub = at.mint("sess-1", Some("impl-1"), "t-2");
    // Bound to the lead by a first write, as the implementer's template binds it.
    match ok(
        &sub,
        json!({ "op": "task.start", "uid": lead, "keep": owner,
                "place": place }),
    ) {
        Response::Taken { taken } => assert!(taken),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        at.holder(&member).as_deref(),
        Some(owner),
        "the member is claimed by the kept owner"
    );
    assert_eq!(
        place_of(&member),
        (
            vec!["swarm-task/g".to_owned()],
            Some("fleet/batch".to_owned())
        )
    );
    // The hold is unchanged: the implementer does not start a member on its own.
    refused(
        &sub,
        json!({ "op": "task.start", "uid": member, "keep": owner,
                "place": { "branch": "swarm-task/other", "repo": "proj", "onto": "fleet/batch" } }),
    );
    assert_eq!(place_of(&member).0, vec!["swarm-task/g".to_owned()]);
}

/// Switching a session to work autonomously is the operator's alone: the container's credential, a
/// coordinator's grant, the session's own main agent and its subagents are all refused it, on and off
/// alike, so no session switches itself or another on. Reading where it stands is open to the roles
/// that read the session summary. The switch is changelogged, and `jkb undo` takes it back.
#[test]
fn only_the_operator_switches_a_session_to_work_autonomously() {
    let kb = Kb::new();
    let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        json!({ "op": "role.map", "agent_type": "jkb-implementer", "role": "implementer" }),
    );
    let (_, coordinator) = grant(&kb.op, "coordinator", None, "c");
    let hook = kb.as_token(&container);
    let mint = |agent: Option<(&str, &str)>, tool: &str| match ok(
        &hook,
        json!({ "op": "attest.mint", "session": "s1", "agent_id": agent.map(|a| a.0),
                "agent_type": agent.map(|a| a.1), "tool_use_id": tool }),
    ) {
        Response::Ticket { token } => token,
        other => panic!("{other:?}"),
    };
    let main = mint(None, "tool-1");
    let sub = mint(Some(("ag1", "jkb-implementer")), "tool-2");
    let toggled = |kb: &Kb| kb.db.read(|c| jkb_core::autonomy::get(c, "s1")).unwrap();
    for on in [true, false] {
        let switch = json!({ "op": "session.autonomy", "session": "s1", "on": on, "repo": "r" });
        for token in [&container, &coordinator, &main, &sub] {
            let e = refused(&kb.as_token(token), switch.clone());
            assert!(e.message.contains("session.autonomy"), "{e:?}");
        }
    }
    assert_eq!(toggled(&kb), None, "nothing a refused call could write");
    // The read is a read: the coordinator and the session's own agent may ask where it stands.
    for b in [&kb.as_token(&coordinator), &kb.as_token(&main), &kb.op] {
        match ok(b, json!({ "op": "session.autonomy", "session": "s1" })) {
            Response::SessionAutonomy { watch, .. } => assert_eq!(watch.state, "off"),
            other => panic!("{other:?}"),
        }
    }
    // With no repo named and none its tasks record, switching on is refused and says why.
    let e = call(
        &kb.op,
        json!({ "op": "session.autonomy", "session": "s1", "on": true }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(e.message.contains("pass `repo`"), "{e:?}");
    match ok(
        &kb.op,
        json!({ "op": "session.autonomy", "session": "s1", "on": true, "repo": "r",
                "idle_after_min": 20 }),
    ) {
        Response::SessionAutonomy { watch, .. } => {
            assert!(watch.on);
            let s = watch.settings.unwrap();
            assert_eq!((s.repo.as_str(), s.idle_after_ms), ("r", 20 * 60_000));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(toggled(&kb).unwrap().set_by, "operator");
    let e = call(
        &kb.op,
        json!({ "op": "session.autonomy", "session": "s1", "on": true, "repo": "r",
                "idle_after_min": 2 }),
    )
    .unwrap_err();
    assert!(e.message.contains("is not 5 to 240 minutes"), "{e:?}");
    kb.db.write_txn("undo", jkb_core::undo::undo_last).unwrap();
    assert_eq!(toggled(&kb), None, "undo takes the switch back");
}

/// A session's strategy is the operator's to choose, as a task's is (`workflow.set`): the container's
/// credential, a coordinator's grant, the session's own main agent and its subagents are all refused
/// it — the preview too. It needs a scope, and a task the session then files is pinned nothing: the
/// grant is read at each act, never written onto a task.
#[test]
fn only_the_operator_chooses_a_sessions_strategy_and_it_pins_nothing() {
    let kb = Kb::new();
    let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        json!({ "op": "role.map", "agent_type": "jkb-implementer", "role": "implementer" }),
    );
    let (_, coordinator) = grant(&kb.op, "coordinator", None, "c");
    let hook = kb.as_token(&container);
    let mint = |agent: Option<(&str, &str)>, tool: &str| match ok(
        &hook,
        json!({ "op": "attest.mint", "session": "s1", "agent_id": agent.map(|a| a.0),
                "agent_type": agent.map(|a| a.1), "tool_use_id": tool }),
    ) {
        Response::Ticket { token } => token,
        other => panic!("{other:?}"),
    };
    let main = mint(None, "tool-1");
    let sub = mint(Some(("ag1", "jkb-implementer")), "tool-2");
    for preview in [false, true] {
        let choose = json!({ "op": "session.strategy", "session": "s1",
                             "strategy": "autonomous", "repos": ["t"], "preview": preview });
        for token in [&container, &coordinator, &main, &sub] {
            let e = refused(&kb.as_token(token), choose.clone());
            assert!(e.message.contains("session.strategy"), "{e:?}");
        }
    }
    let chosen = |kb: &Kb| {
        kb.db
            .read(|c| jkb_core::claude_session::strategy::get(c, "s1"))
            .unwrap()
    };
    assert_eq!(chosen(&kb), None, "nothing a refused call could write");

    // A strategy with no scope is refused, and so is a repository jkb does not know.
    crate::test_repo::mount(&kb.db);
    for repos in [json!([]), json!(["nowhere"])] {
        let e = call(
            &kb.op,
            json!({ "op": "session.strategy", "session": "s1", "strategy": "autonomous",
                    "repos": repos }),
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    }
    assert_eq!(chosen(&kb), None);

    match ok(
        &kb.op,
        json!({ "op": "session.strategy", "session": "s1", "strategy": "autonomous",
                "repos": ["t"] }),
    ) {
        Response::SessionStrategy {
            strategy,
            repos,
            applied,
            ..
        } => assert_eq!(
            (strategy.as_deref(), repos, applied),
            (Some("autonomous"), vec!["t".to_owned()], true)
        ),
        other => panic!("{other:?}"),
    }
    assert_eq!(chosen(&kb).as_deref(), Some("autonomous"));

    let runs = |kb: &Kb, uid: String| {
        kb.db
            .read(move |c| {
                let id = jkb_core::item::id_for_uid(c, &uid)?.expect("task");
                Ok(jkb_core::workflow::store::current(c, id)?.source)
            })
            .unwrap()
    };
    let main = mint(None, "tool-3");
    let filed = add(&kb.as_token(&main), "filed by the session");
    assert_eq!(runs(&kb, filed), "default:design-reviewed");
    let operators = add(&kb.op, "filed by the operator");
    assert_eq!(runs(&kb, operators), "default:design-reviewed");

    // "App default" clears it.
    match ok(&kb.op, json!({ "op": "session.strategy", "session": "s1" })) {
        Response::SessionStrategy { strategy, .. } => assert_eq!(strategy, None),
        other => panic!("{other:?}"),
    }
    assert_eq!(chosen(&kb), None);
}

/// The work queue: Claude proposes (the design permission, never a caller held to one task); only
/// the operator accepts, rejects, pins, unpins and moves; anyone may read it and its prompt.
#[test]
fn queue_proposals_are_claudes_and_decisions_the_operators() {
    let kb = Kb::new();
    crate::test_repo::know(&kb.db, &["app"]);
    let plan = kb
        .db
        .write_txn("t", |c, m| {
            let d = jkb_core::design::create(
                c,
                m,
                "app",
                "Queue",
                "Body.",
                &jkb_core::design::Author::operator(),
            )?
            .uid;
            Ok(jkb_core::plan::create(c, m, &d, "Ship", &[])?.uid)
        })
        .unwrap();
    let a = add(&kb.op, "task a");
    let (_, designer) = grant(&kb.op, "designer", None, "d");
    let (_, scoped) = grant(&kb.op, "coordinator", Some(&a), "c");
    let (_, worker) = grant(&kb.op, "implementer", Some(&a), "i");
    let d = kb.as_token(&designer);

    for reader in [&d, &kb.as_token(&worker)] {
        ok(reader, json!({ "op": "queue.show", "repo": "app" }));
        ok(reader, json!({ "op": "queue.show" }));
        match ok(reader, json!({ "op": "queue.prompt", "repo": "app" })) {
            Response::QueuePrompt { prompt } => assert!(prompt.contains(&plan), "{prompt}"),
            other => panic!("{other:?}"),
        }
    }
    let propose = json!({ "op": "queue.propose", "repo": "app", "against": 0,
                          "entries": [{ "uid": plan, "reason": "the only plan" }] });
    let e = refused(&kb.as_token(&scoped), propose.clone());
    assert!(e.message.contains("no one task owns"), "{e:?}");
    let seq = match ok(&d, propose) {
        Response::Queue { queue } => {
            assert!(!queue.proposal.as_ref().unwrap().by.is_empty());
            queue.proposal.unwrap().seq
        }
        other => panic!("{other:?}"),
    };
    for decision in [
        json!({ "op": "queue.accept", "repo": "app", "proposal": seq }),
        json!({ "op": "queue.reject", "repo": "app", "proposal": seq }),
        json!({ "op": "queue.pin", "repo": "app", "uid": plan, "expected": seq }),
        json!({ "op": "queue.unpin", "repo": "app", "uid": plan, "expected": seq }),
        json!({ "op": "queue.move", "repo": "app", "uid": plan, "to": 0, "expected": seq }),
        json!({ "op": "queue.move", "global": true, "uid": plan, "to": 0, "expected": 0 }),
    ] {
        for who in [&d, &kb.as_token(&scoped), &kb.as_token(&worker)] {
            let e = refused(who, decision.clone());
            assert!(e.message.contains("operator"), "{decision}: {e:?}");
        }
    }
    match ok(
        &kb.op,
        json!({ "op": "queue.accept", "repo": "app", "proposal": seq }),
    ) {
        Response::Queue { queue } => {
            assert_eq!(queue.entries[0].uid, plan);
            assert_eq!(queue.entries[0].reason, "the only plan");
            assert!(queue.proposal.is_none());
        }
        other => panic!("{other:?}"),
    }
    let e = call(
        &kb.op,
        json!({ "op": "queue.accept", "repo": "app", "proposal": seq }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Stale, "{e:?}");
    let e = call(
        &kb.op,
        json!({ "op": "queue.show", "repo": "app", "global": true }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
}

// -------------------------------------------------------------------------------------------------
// The work board, and `workflow.fire` with `from`
// -------------------------------------------------------------------------------------------------

fn board(b: &LocalBackend, r: serde_json::Value) -> crate::tasks::Board {
    match ok(b, r) {
        Response::Board { board } => *board,
        other => panic!("{other:?}"),
    }
}

fn fired(b: &LocalBackend, r: serde_json::Value) -> super::WorkflowMove {
    match ok(b, r) {
        Response::WorkflowMoved { outcome } => outcome,
        other => panic!("{other:?}"),
    }
}

/// The one-rule pin: for a task in every phase under every preset, as each role, the board's
/// allowed moves are exactly `workflow.show`'s `may_fire`.
#[test]
fn the_board_s_moves_and_workflow_show_agree_for_every_phase_preset_and_role() {
    let kb = Kb::new();
    let mut tasks = Vec::new();
    for p in PRESETS {
        for phase in [
            "design",
            "design_review",
            "implement",
            "review",
            "systemic_review",
            "landable",
            "landed",
            "cancelled",
        ] {
            let uid = add(&kb.op, &format!("{} at {phase}", p.name));
            ok(
                &kb.op,
                json!({ "op": "workflow.set", "uid": uid, "strategy": p.name }),
            );
            if phase != "design" {
                let m = fired(
                    &kb.op,
                    json!({ "op": "workflow.fire", "uid": uid, "event": "override",
                            "to": phase, "reason": "fixture" }),
                );
                assert!(m.moved, "{m:?}");
            }
            tasks.push(uid);
        }
    }
    let mut callers = vec![kb.op.clone()];
    for role in [
        "coordinator",
        "designer",
        "implementer",
        "reviewer",
        "systemic_reviewer",
    ] {
        let (_, token) = grant(&kb.op, role, None, role);
        callers.push(kb.as_token(&token));
    }
    for caller in &callers {
        let b = board(caller, json!({ "op": "task.board" }));
        let mut seen = 0;
        for card in &b.cards {
            if !tasks.contains(&card.hold.uid) {
                continue;
            }
            seen += 1;
            let show = match ok(
                caller,
                json!({ "op": "workflow.show", "uid": card.hold.uid }),
            ) {
                Response::Workflow { workflow } => workflow,
                other => panic!("{other:?}"),
            };
            let allowed: Vec<String> = card
                .moves
                .iter()
                .filter(|m| m.allowed)
                .map(|m| m.event.as_str().to_owned())
                .collect();
            assert_eq!(allowed, show.may_fire, "{}", card.hold.title);
            assert_eq!(card.next_role, show.next_role, "{}", card.hold.title);
        }
        // The open ones are on the board; the settled ones are asked for apart.
        assert_eq!(seen, PRESETS.len() * 6);
        let settled = board(caller, json!({ "op": "task.board", "settled": true }));
        assert_eq!(
            settled
                .cards
                .iter()
                .filter(|c| tasks.contains(&c.hold.uid))
                .count(),
            tasks.len()
        );
    }
}

fn counts(kb: &Kb) -> (i64, i64) {
    kb.db
        .read(|c| {
            Ok((
                c.query_row("SELECT COUNT(*) FROM changelog", [], |r| r.get(0))?,
                c.query_row("SELECT COUNT(*) FROM workflow_transitions", [], |r| {
                    r.get(0)
                })?,
            ))
        })
        .unwrap()
}

#[test]
fn a_fire_round_trips_with_and_without_from_and_leaves_it_out_when_absent() {
    for (from, decisions) in [
        (None, None),
        (
            Some("implement".to_owned()),
            Some(vec!["security".to_owned()]),
        ),
    ] {
        let request = crate::Request::WorkflowFire {
            uid: "task:x".into(),
            event: "cancel".into(),
            reason: None,
            to: None,
            from: from.clone(),
            decisions: decisions.clone(),
            design_digest: from.as_ref().map(|_| "ab".repeat(32)),
        };
        let wire = serde_json::to_value(&request).unwrap();
        assert_eq!(wire.get("from").is_some(), from.is_some(), "{wire}");
        assert_eq!(
            wire.get("design_digest").is_some(),
            from.is_some(),
            "left out when absent: {wire}"
        );
        assert_eq!(
            wire.get("decisions").is_some(),
            decisions.is_some(),
            "{wire}"
        );
        let back: crate::Request = serde_json::from_value(wire).unwrap();
        assert_eq!(back, request);
    }
}

#[test]
fn a_fire_from_a_phase_the_task_has_left_is_refused_and_writes_nothing() {
    let kb = Kb::new();
    let a = add(&kb.op, "task a");
    let before = counts(&kb);
    let stale = fired(
        &kb.op,
        json!({ "op": "workflow.fire", "uid": a, "event": "cancel", "from": "implement" }),
    );
    assert!(!stale.moved);
    assert_eq!(stale.phase, "design");
    let why = stale.refusal.unwrap();
    assert!(
        why.contains("`implement`") && why.contains("`design`"),
        "{why}"
    );
    assert_eq!(counts(&kb), before, "nothing written");
    // From the phase it is in, it fires.
    let m = fired(
        &kb.op,
        json!({ "op": "workflow.fire", "uid": a, "event": "submit_design", "from": "design" }),
    );
    assert!(m.moved, "{m:?}");
    assert_eq!(m.phase, "design_review");
    // Without `from`, as before.
    let m = fired(
        &kb.op,
        json!({ "op": "workflow.fire", "uid": a, "event": "approve_design" }),
    );
    assert!(m.moved, "{m:?}");
    // A phase that does not exist is invalid, not a refusal.
    let e = call(
        &kb.op,
        json!({ "op": "workflow.fire", "uid": a, "event": "cancel", "from": "nowhere" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
}

/// `uid`'s workflow, as `workflow.show` answers `b`.
fn shown(b: &LocalBackend, uid: &str) -> super::WorkflowView {
    match ok(b, json!({ "op": "workflow.show", "uid": uid })) {
        Response::Workflow { workflow } => *workflow,
        other => panic!("{other:?}"),
    }
}

/// A task whose body holds a Design section, submitted for review by the operator: at `design_review`.
fn in_design_review(kb: &Kb, design: &str) -> String {
    let a = add(&kb.op, "task a");
    ok(
        &kb.op,
        json!({ "op": "task.edit", "uid": a, "text": design, "append": true }),
    );
    let m = fired(
        &kb.op,
        json!({ "op": "workflow.fire", "uid": a, "event": "submit_design" }),
    );
    assert_eq!(m.phase, "design_review", "{m:?}");
    a
}

const DESIGN: &str = "Design:\n\nSummary: read it once.\n\nRead the config once.\n\n\
                      Operator decisions:\n- none";

#[test]
fn workflow_show_carries_the_governing_design_only_in_design_review() {
    let kb = Kb::new();
    let a = add(&kb.op, "task a");
    ok(
        &kb.op,
        json!({ "op": "task.edit", "uid": a, "text": DESIGN, "append": true }),
    );
    assert_eq!(shown(&kb.op, &a).design, None, "at `design`: not read");
    fired(
        &kb.op,
        json!({ "op": "workflow.fire", "uid": a, "event": "submit_design" }),
    );
    let view = shown(&kb.op, &a);
    let design = view.design.expect("at `design_review`");
    assert_eq!(design.text, DESIGN);
    assert_eq!(design.summary, "read it once.");
    assert_eq!(
        design.decisions_text.as_deref(),
        Some("Operator decisions:\n- none")
    );
    assert_eq!(
        design.digest,
        jkb_core::workflow::approvals::digest_of(DESIGN)
    );
    let wire = serde_json::to_value(shown(&kb.op, &a)).unwrap();
    assert_eq!(wire["design"]["digest"], design.digest.as_str());
    fired(
        &kb.op,
        json!({ "op": "workflow.fire", "uid": a, "event": "approve_design" }),
    );
    let view = serde_json::to_value(shown(&kb.op, &a)).unwrap();
    assert!(view.get("design").is_none(), "left out after: {view}");
    // A task in review whose body has no Design section has none to serve.
    let b = add(&kb.op, "task b");
    fired(
        &kb.op,
        json!({ "op": "workflow.fire", "uid": b, "event": "submit_design" }),
    );
    assert_eq!(shown(&kb.op, &b).design, None);
}

#[test]
fn an_approval_naming_the_digest_read_fires_and_a_stale_one_moves_nothing() {
    let kb = Kb::new();
    let a = in_design_review(&kb, DESIGN);
    let read = shown(&kb.op, &a).design.unwrap().digest;
    // The designer edits the design after the operator opened it.
    ok(
        &kb.op,
        json!({ "op": "task.edit", "uid": a, "text": "One more line.", "append": true }),
    );
    let before = counts(&kb);
    let e = call(
        &kb.op,
        json!({ "op": "workflow.fire", "uid": a, "event": "approve_design",
                "from": "design_review", "design_digest": read }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Stale, "{e:?}");
    assert_eq!(e.message, super::DESIGN_CHANGED);
    assert_eq!(counts(&kb), before, "nothing written: the log is unchanged");
    assert_eq!(shown(&kb.op, &a).phase, "design_review");
    // Read again, the new digest fires.
    let now = shown(&kb.op, &a).design.unwrap().digest;
    assert_ne!(now, read);
    let m = fired(
        &kb.op,
        json!({ "op": "workflow.fire", "uid": a, "event": "approve_design",
                "from": "design_review", "design_digest": now }),
    );
    assert!(m.moved, "{m:?}");
    assert_eq!(m.phase, "implement");
}

#[test]
fn without_a_digest_an_approval_fires_as_before() {
    let kb = Kb::new();
    let a = in_design_review(&kb, DESIGN);
    ok(
        &kb.op,
        json!({ "op": "task.edit", "uid": a, "text": "Edited.", "append": true }),
    );
    let m = fired(
        &kb.op,
        json!({ "op": "workflow.fire", "uid": a, "event": "approve_design" }),
    );
    assert!(m.moved, "{m:?}");
}

#[test]
fn a_rejection_naming_the_digest_records_its_reason() {
    let kb = Kb::new();
    let a = in_design_review(&kb, DESIGN);
    let digest = shown(&kb.op, &a).design.unwrap().digest;
    let m = fired(
        &kb.op,
        json!({ "op": "workflow.fire", "uid": a, "event": "reject_design",
                "reason": "split the second step", "from": "design_review",
                "design_digest": digest }),
    );
    assert!(m.moved, "{m:?}");
    assert_eq!(m.phase, "design");
    let history = shown(&kb.op, &a).history;
    let last = history.last().unwrap();
    assert!(
        last.contains("reject_design") && last.ends_with(": split the second step"),
        "{history:?}"
    );
}

/// The digest only ever adds a refusal: a caller the strategy refuses is refused with the right
/// digest too, and a digest given to any other event is invalid rather than ignored.
#[test]
fn a_digest_never_lets_a_refused_fire_through() {
    let kb = Kb::new();
    let a = in_design_review(&kb, DESIGN);
    let digest = shown(&kb.op, &a).design.unwrap().digest;
    let (_, coord) = grant(&kb.op, "coordinator", Some(&a), "c");
    let c = kb.as_token(&coord);
    assert!(
        !shown(&c, &a)
            .may_fire
            .contains(&"approve_design".to_owned()),
        "the default strategy keeps approval the operator's"
    );
    let before = counts(&kb);
    let no = fired(
        &c,
        json!({ "op": "workflow.fire", "uid": a, "event": "approve_design",
                "design_digest": digest }),
    );
    assert!(!no.moved, "{no:?}");
    assert!(no.refusal.is_some(), "{no:?}");
    assert_eq!(counts(&kb), before);
    for event in ["submit_design", "cancel"] {
        let e = call(
            &kb.op,
            json!({ "op": "workflow.fire", "uid": a, "event": event, "reason": "r",
                    "design_digest": digest }),
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::Invalid, "{event}: {e:?}");
    }
    assert_eq!(counts(&kb), before);
    assert_eq!(shown(&kb.op, &a).phase, "design_review");
}

#[test]
fn every_principal_reads_the_board_and_sees_its_own_refusals() {
    let kb = Kb::new();
    let a = add(&kb.op, "task a");
    let request = crate::Request::TaskBoard {
        repo: None,
        plan: None,
        no_plan: false,
        step: None,
        strategy: None,
        claimed: None,
        settled: false,
        limit: None,
        lane: None,
        state: None,
        offset: 0,
    };
    assert_eq!(request.permission(), OpPermission::Read);
    assert!(matches!(request.target(), super::Target::Free));
    let (_, scoped) = grant(&kb.op, "implementer", Some(&a), "i");
    let b = board(&kb.as_token(&scoped), json!({ "op": "task.board" }));
    let card = b.cards.iter().find(|c| c.hold.uid == a).unwrap();
    let submit = card
        .moves
        .iter()
        .find(|m| m.event.as_str() == "submit_design")
        .unwrap();
    assert!(!submit.allowed, "an implementer may not submit a design");
    assert!(submit.refusal.as_deref().unwrap().contains("designer"));
    let e = call(
        &kb.op,
        json!({ "op": "task.board", "plan": "plan:x", "no_plan": true }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(
        serde_json::from_value::<crate::Request>(json!({ "op": "task.board", "colour": "red" }))
            .is_err(),
        "an unknown field is refused"
    );
}

/// `jkb task reconcile --confirm` closes through `task.close_merged`, a `Land` op: an implementer
/// bound to the very task — attested or holding a grant — is refused it at dispatch, so nothing
/// closes on ancestry evidence without the operator or a coordinator.
#[test]
fn an_implementer_cannot_confirm_a_reconciled_landing() {
    let kb = Kb::new();
    let a = add_in_repo(&kb.op, "task a");
    ok(
        &kb.op,
        json!({ "op": "task.set", "uid": a, "status": "in_progress" }),
    );
    // The strategy whose `lands` toggle admits a coordinator: still no implementer.
    ok(
        &kb.op,
        json!({ "op": "workflow.set", "uid": a, "strategy": "autonomous" }),
    );
    let confirm = json!({ "op": "task.close_merged", "uid": a, "merged": "yes",
                          "observed": { "live_landing": false }, "head": LANDED_HEAD });
    let (_, granted) = grant(&kb.op, "implementer", Some(&a), "impl");
    let e = refused(&kb.as_token(&granted), confirm.clone());
    assert!(e.message.contains("does not let this caller land"), "{e:?}");

    let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        json!({ "op": "role.map", "agent_type": "implementer", "role": "implementer" }),
    );
    let hook = kb.as_token(&container);
    let ticket = |tool: &str| match ok(
        &hook,
        json!({ "op": "attest.mint", "session": "s1", "agent_id": "ag1",
                "agent_type": "implementer", "tool_use_id": tool }),
    ) {
        Response::Ticket { token } => kb.as_token(&token),
        other => panic!("{other:?}"),
    };
    ok(&ticket("tool-1"), json!({ "op": "role.bind", "uid": a }));
    let e = refused(&ticket("tool-2"), confirm.clone());
    assert!(e.message.contains("does not let this caller land"), "{e:?}");

    match ok(&kb.op, json!({ "op": "task.show", "uid": a })) {
        Response::Task { task, .. } => assert_eq!(task.item.status.as_deref(), Some("in_progress")),
        other => panic!("{other:?}"),
    }
    // A coordinator may.
    let (_, coordinator) = grant(&kb.op, "coordinator", None, "coord");
    match ok(&kb.as_token(&coordinator), confirm) {
        Response::Closed { refusal } => assert_eq!(refusal, None),
        other => panic!("{other:?}"),
    }
}

/// A repository's forge pin decides where the host's tokens go, so only the operator writes it —
/// through `repos/jkb` or its case variant `repos/JKB` alike — while every role may read it. With no
/// host poller here, the answer says there is no proposal rather than guessing one.
#[test]
fn only_the_operator_pins_a_forge_and_every_role_reads_it() {
    let kb = Kb::new();
    crate::test_repo::know(&kb.db, &["jkb"]);
    let pin = json!({ "op": "repo.forge", "repo": "jkb",
                      "set": { "forge": "github:o/jkb", "repo_id": 42 } });
    for role in [
        "coordinator",
        "designer",
        "implementer",
        "reviewer",
        "systemic_reviewer",
        "investigator",
    ] {
        let (_, token) = grant(&kb.op, role, None, "x");
        let as_role = kb.as_token(&token);
        for repo in ["jkb", "JKB"] {
            let mut ask = pin.clone();
            ask["repo"] = json!(repo);
            let e = refused(&as_role, ask);
            assert!(e.message.contains("repo.forge"), "{role}: {e:?}");
            refused(&as_role, json!({ "op": "repo.forge", "repo": repo }));
            // A forge move retires every recorded pull request number: the operator's too.
            let e = refused(
                &as_role,
                json!({ "op": "repo.forge", "repo": repo,
                        "set": { "forge": "github:o/jkb", "repo_id": 43, "moved": true } }),
            );
            assert!(e.message.contains("repo.forge"), "{role}: {e:?}");
        }
        match ok(&as_role, json!({ "op": "repo.forge.show", "repo": "JKB" })) {
            Response::RepoForge { pin, .. } => assert_eq!(pin, None, "{role}"),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(
        kb.db.read(|c| jkb_core::repo_forge::get(c, "jkb")).unwrap(),
        None,
        "no refused write landed"
    );
    match ok(&kb.op, pin) {
        Response::RepoForge {
            repo,
            pin,
            proposal,
            proposal_error,
            epochs,
            ..
        } => {
            assert_eq!(repo, "jkb");
            assert!(
                epochs.is_empty(),
                "a first pin with no --moved records no epoch"
            );
            let pin = pin.unwrap();
            assert_eq!((pin.forge.as_str(), pin.repo_id), ("github:o/jkb", 42));
            assert_eq!(pin.pinned_by, "operator");
            assert_eq!(proposal, None);
            assert!(proposal_error.unwrap().contains("no host poller"));
        }
        other => panic!("{other:?}"),
    }
    let (_, token) = grant(&kb.op, "coordinator", None, "y");
    match ok(
        &kb.as_token(&token),
        json!({ "op": "repo.forge.show", "repo": "JKB" }),
    ) {
        Response::RepoForge { repo, pin, .. } => {
            assert_eq!(repo, "JKB");
            assert_eq!(pin.unwrap().forge, "github:o/jkb");
        }
        other => panic!("{other:?}"),
    }
    // A malformed id, or no numeric id, is refused even to the operator.
    for set in [
        json!({ "forge": "github:o/jkb.git", "repo_id": 1 }),
        json!({ "forge": "o/jkb", "repo_id": 1 }),
        json!({ "forge": "github:o/jkb", "repo_id": 0 }),
    ] {
        let e = call(
            &kb.op,
            json!({ "op": "repo.forge", "repo": "jkb", "set": set }),
        )
        .expect_err("refused");
        assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    }
    // The operator clears it.
    match ok(&kb.op, json!({ "op": "repo.forge", "repo": "JKB" })) {
        Response::RepoForge { pin, .. } => assert_eq!(pin, None),
        other => panic!("{other:?}"),
    }
}

/// A re-pin to another repository is a forge move: refused to the operator too unless it says so,
/// and then recorded as an epoch, which a clear keeps.
#[test]
fn a_forge_move_is_said_and_recorded() {
    let kb = Kb::new();
    crate::test_repo::know(&kb.db, &["jkb"]);
    ok(
        &kb.op,
        json!({ "op": "repo.forge", "repo": "jkb",
                "set": { "forge": "github:o/jkb", "repo_id": 42 } }),
    );
    // Another repository under the pin, without --moved, is refused; with it, it records an epoch.
    let e = call(
        &kb.op,
        json!({ "op": "repo.forge", "repo": "jkb",
                "set": { "forge": "github:o/jkb", "repo_id": 43 } }),
    )
    .expect_err("refused");
    assert!(e.message.contains("--moved"), "{e:?}");
    match ok(
        &kb.op,
        json!({ "op": "repo.forge", "repo": "jkb",
                "set": { "forge": "github:o/jkb", "repo_id": 43, "moved": true } }),
    ) {
        Response::RepoForge { pin, epochs, .. } => {
            assert_eq!(pin.unwrap().repo_id, 43);
            assert_eq!(epochs.len(), 1);
            assert_eq!(epochs[0].from.as_deref(), Some("github:o/jkb"));
            assert_eq!(
                (epochs[0].from_repo_id, epochs[0].to_repo_id),
                (Some(42), 43)
            );
            assert_eq!(epochs[0].moved_by, "operator");
        }
        other => panic!("{other:?}"),
    }
    // The operator clears it, and the epoch stays.
    match ok(&kb.op, json!({ "op": "repo.forge", "repo": "JKB" })) {
        Response::RepoForge { pin, epochs, .. } => {
            assert_eq!(pin, None);
            assert_eq!(epochs.len(), 1, "a clear keeps the epochs");
        }
        other => panic!("{other:?}"),
    }
}

/// An older client's pin carries no `moved`, and parses as no move: a changed repository from it is
/// refused, never applied silently.
#[test]
fn an_older_client_s_pin_parses_as_no_move() {
    let ask: crate::ci_poll::ForgePinAsk =
        serde_json::from_value(json!({ "forge": "github:o/r", "repo_id": 7 })).unwrap();
    assert!(!ask.moved);
    assert_eq!(
        serde_json::to_value(&ask).unwrap(),
        json!({ "forge": "github:o/r", "repo_id": 7 }),
        "a pin that is no move is sent as an older client sends it"
    );
}
