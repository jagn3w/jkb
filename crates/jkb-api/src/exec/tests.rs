//! The run-request ops: who may ask (an attested session, never the operator or a grant), who may
//! answer (the operator alone), and that a session reads only its own requests.

use std::sync::Arc;

use jkb_core::Db;
use jkb_rbac::Grants as _;
use serde_json::{json, Value};

use crate::rbac::{Caller, OpPermission, Tickets, OP_GRANTS};
use crate::{ApiError, Backend, ErrorCode, LocalBackend, Response};

fn call(b: &LocalBackend, r: &Value) -> Result<Response, ApiError> {
    b.call(serde_json::from_value(crate::test_repo::in_repo(b, r.clone())).expect("request parses"))
}

fn ok(b: &LocalBackend, r: &Value) -> Response {
    call(b, r).unwrap_or_else(|e| panic!("{r}: {e:?}"))
}

fn code(b: &LocalBackend, r: &Value) -> ErrorCode {
    call(b, r).expect_err(&r.to_string()).code
}

struct Kb {
    db: Db,
    op: LocalBackend,
    tickets: Arc<Tickets>,
    container: String,
}

impl Kb {
    fn new() -> Self {
        let db = Db::open_in_memory().unwrap();
        let tickets = Arc::new(Tickets::default());
        let op = LocalBackend::new(db.clone()).with_tickets(Arc::clone(&tickets));
        let container = match ok(&op, &json!({ "op": "role.rotate_container" })) {
            Response::Granted { token, .. } => token,
            other => panic!("{other:?}"),
        };
        for (t, r) in [("implementer", "implementer"), ("reviewer", "reviewer")] {
            ok(
                &op,
                &json!({ "op": "role.map", "agent_type": t, "role": r }),
            );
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

    /// A tool call's backend: `session`'s main session, or its subagent `agent` of type `kind`.
    fn ticket(&self, session: &str, agent: Option<(&str, &str)>, tool: &str) -> LocalBackend {
        let hook = self.as_token(&self.container);
        let token = match ok(
            &hook,
            &json!({ "op": "attest.mint", "session": session,
                     "agent_id": agent.map(|a| a.0), "agent_type": agent.map(|a| a.1),
                     "tool_use_id": tool }),
        ) {
            Response::Ticket { token } => token,
            other => panic!("{other:?}"),
        };
        self.as_token(&token)
    }
}

fn ask(argv: &[&str]) -> Value {
    json!({ "op": "exec.request", "target": "host", "dir": "/w/repo", "dir_side": "host",
            "argv": argv, "reason": "the sandbox cannot reach the host's docker",
            "pin": { "head": "ab".repeat(20), "changes": "cd".repeat(32) } })
}

fn requested(r: Response) -> (crate::exec::ExecView, bool) {
    match r {
        Response::ExecRequested { request, folded } => (request, folded),
        other => panic!("{other:?}"),
    }
}

fn view(r: Response) -> crate::exec::ExecView {
    match r {
        Response::ExecRequest { request } => request,
        other => panic!("{other:?}"),
    }
}

#[test]
fn every_role_but_the_operator_may_ask_and_none_may_answer() {
    use jkb_core::roles::Role;
    use jkb_rbac::Role as _;
    // Every role but the operator and the three deliberation roles, whose host questions go back to
    // their coordinator.
    for role in Role::ALL.iter().copied().filter(|r| *r != Role::Operator) {
        assert_eq!(
            OP_GRANTS.permits(role, OpPermission::ExecRequest),
            !role.deliberates(),
            "{role:?}"
        );
    }
    for op in [
        json!({ "op": "exec.begin", "id": "exec-1", "runner": "r" }),
        json!({ "op": "exec.decline", "id": "exec-1", "note": "n" }),
        json!({ "op": "exec.refuse", "id": "exec-1", "reason": "dir_gone" }),
        json!({ "op": "exec.finish", "id": "exec-1", "runner": "r", "outcome": "exited",
                "exit_status": 0, "total_bytes": 0 }),
        json!({ "op": "exec.output", "id": "exec-1", "runner": "r", "chunk_b64": "eA==" }),
    ] {
        let r: crate::Request = serde_json::from_value(op).unwrap();
        assert_eq!(r.permission(), OpPermission::Admin, "{}", r.op());
    }
}

#[test]
fn an_implementer_asks_in_its_own_name_and_cannot_answer_itself() {
    let kb = Kb::new();
    let task = match ok(&kb.op, &json!({ "op": "task.add", "text": "build it" })) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    let imp = kb.ticket("s1", Some(("ag1", "implementer")), "t1");
    ok(&imp, &json!({ "op": "role.bind", "uid": task }));
    let imp = kb.ticket("s1", Some(("ag1", "implementer")), "t2");
    let (r, folded) = requested(ok(&imp, &ask(&["./scripts/check.sh"])));
    assert!(!folded);
    assert_eq!(r.state, "pending");
    assert_eq!(r.session, "s1");
    assert_eq!(r.agent_type.as_deref(), Some("implementer"));
    assert_eq!(r.role, "implementer");
    assert_eq!(
        r.task.as_deref(),
        Some(task.as_str()),
        "the bound task is recorded"
    );
    assert_eq!(r.topic, format!("exec/{}", &r.id["exec-".len()..]));

    // Asking again folds.
    let (again, folded) = requested(ok(&imp, &ask(&["./scripts/check.sh"])));
    assert!(folded);
    assert_eq!(again.id, r.id);

    // Not one of the moves out of pending is the session's.
    let id = r.id.clone();
    for op in [
        json!({ "op": "exec.begin", "id": id, "runner": "me",
                "recomputed_pin": { "head": "ab".repeat(20), "changes": "cd".repeat(32) } }),
        json!({ "op": "exec.decline", "id": id, "note": "n" }),
        json!({ "op": "exec.refuse", "id": id, "reason": "dir_gone" }),
        json!({ "op": "exec.finish", "id": id, "runner": "me", "outcome": "exited",
                "exit_status": 0, "total_bytes": 0 }),
        json!({ "op": "exec.output", "id": id, "runner": "me", "chunk_b64": "eA==" }),
    ] {
        assert_eq!(code(&imp, &op), ErrorCode::Forbidden, "{op}");
    }
    // …nor may it forge a message on its topic.
    let forged = json!({ "op": "mq.send", "topic": r.topic, "key": "k", "kind": "exec.end",
                         "payload": { "state": "finished", "exit_status": 0 }, "producer": "x" });
    assert_eq!(code(&imp, &forged), ErrorCode::Invalid);
    assert_eq!(
        view(ok(&imp, &json!({ "op": "exec.status", "id": id }))).state,
        "pending"
    );
}

#[test]
fn an_unbound_subagent_and_a_main_session_may_ask_too() {
    let kb = Kb::new();
    let rev = kb.ticket("s1", Some(("ag2", "reviewer")), "t1");
    let (r, _) = requested(ok(&rev, &ask(&["ls"])));
    assert_eq!((r.role.as_str(), r.task.as_deref()), ("reviewer", None));
    let main = kb.ticket("s1", None, "t2");
    let (m, _) = requested(ok(&main, &ask(&["ls", "-la"])));
    assert_eq!(
        m.role, "coordinator",
        "the main session holds the container's role"
    );
    assert_eq!(m.agent_type, None);
}

#[test]
fn the_operator_and_a_grant_name_no_session_and_cannot_ask() {
    let kb = Kb::new();
    let e = call(&kb.op, &ask(&["ls"])).unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden);
    assert!(e.message.contains("names no session"), "{e:?}");
    let grant = kb.as_token(&kb.container);
    assert_eq!(code(&grant, &ask(&["ls"])), ErrorCode::Forbidden);
    assert_eq!(
        code(&grant, &json!({ "op": "exec.list" })),
        ErrorCode::Forbidden
    );
}

#[test]
fn a_session_reads_only_its_own_requests_and_the_operator_reads_all() {
    let kb = Kb::new();
    let s1 = kb.ticket("s1", None, "t1");
    let s2 = kb.ticket("s2", None, "t2");
    let (a, _) = requested(ok(&s1, &ask(&["a"])));
    let (b, _) = requested(ok(&s2, &ask(&["b"])));
    assert_eq!(
        code(&s2, &json!({ "op": "exec.status", "id": a.id })),
        ErrorCode::NotFound,
        "another session's request does not exist for it"
    );
    let ids = |r: Response| match r {
        Response::ExecRequests { requests, .. } => {
            requests.into_iter().map(|v| v.id).collect::<Vec<_>>()
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(
        ids(ok(&s1, &json!({ "op": "exec.list" }))),
        vec![a.id.clone()]
    );
    assert_eq!(
        ids(ok(
            &kb.op,
            &json!({ "op": "exec.list", "state": "pending" })
        )),
        vec![a.id.clone(), b.id.clone()]
    );
    assert_eq!(
        code(&kb.op, &json!({ "op": "exec.list", "state": "approved" })),
        ErrorCode::Invalid
    );
    assert_eq!(
        code(&kb.op, &json!({ "op": "exec.status", "id": "exec-999" })),
        ErrorCode::NotFound
    );
}

#[test]
fn the_operator_runs_a_request_and_the_session_reads_how_it_ended() {
    let kb = Kb::new();
    let s1 = kb.ticket("s1", None, "t1");
    let (r, _) = requested(ok(&s1, &ask(&["make"])));
    let pin = json!({ "head": "ab".repeat(20), "changes": "cd".repeat(32) });
    match ok(
        &kb.op,
        &json!({ "op": "exec.begin", "id": r.id, "runner": "app:1", "recomputed_pin": pin }),
    ) {
        Response::ExecBegun { begun, request } => {
            assert_eq!(begun, "running");
            assert_eq!(request.runner.as_deref(), Some("app:1"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        code(
            &kb.op,
            &json!({ "op": "exec.begin", "id": r.id, "runner": "app:1", "recomputed_pin": pin })
        ),
        ErrorCode::Stale,
        "a request runs once"
    );
    match ok(
        &kb.op,
        &json!({ "op": "exec.output", "id": r.id, "runner": "app:1", "chunk_b64": "aGkK" }),
    ) {
        Response::ExecOutputSent { n, .. } => assert_eq!(n, 0),
        other => panic!("{other:?}"),
    }
    let done = view(ok(
        &kb.op,
        &json!({ "op": "exec.finish", "id": r.id, "runner": "app:1", "outcome": "exited",
                 "exit_status": 2, "tail_b64": "aGkK", "total_bytes": 3,
                 "log_path": "/logs/x.log" }),
    ));
    assert_eq!(
        (done.state.as_str(), done.exit_status),
        ("finished", Some(2))
    );
    let seen = view(ok(&s1, &json!({ "op": "exec.status", "id": r.id })));
    let out = seen.output.expect("the output is on the status");
    assert_eq!(out.tail_b64, "aGkK");
    assert_eq!(out.chunks, 1);
    assert_eq!(out.log_path.as_deref(), Some("/logs/x.log"));
}

#[test]
fn a_begin_re_pins_onto_the_verified_base_it_names_and_the_view_carries_both_pins() {
    let kb = Kb::new();
    let s1 = kb.ticket("s1", None, "t1");
    let (r, _) = requested(ok(&s1, &ask(&["jkb", "workflow", "fire"])));
    let base = "c8".repeat(20);
    let onto = json!({ "head": base, "changes": "09".repeat(32) });
    // A session may not re-pin its own request: `exec.begin` is the operator's runner's.
    assert_eq!(
        code(
            &s1,
            &json!({ "op": "exec.begin", "id": r.id, "runner": "me", "recomputed_pin": onto,
                     "repin_base": base })
        ),
        ErrorCode::Forbidden
    );
    // A re-pin onto a pin not labelled with the base is a runner's bug: refused, consuming nothing.
    assert_eq!(
        code(
            &kb.op,
            &json!({ "op": "exec.begin", "id": r.id, "runner": "app:1",
                     "recomputed_pin": { "head": "ab".repeat(20), "changes": "00".repeat(32) },
                     "repin_base": base })
        ),
        ErrorCode::Invalid
    );
    match ok(
        &kb.op,
        &json!({ "op": "exec.begin", "id": r.id, "runner": "app:1", "recomputed_pin": onto,
                 "repin_base": base }),
    ) {
        Response::ExecBegun { begun, request } => {
            assert_eq!(begun, "running");
            assert_eq!(request.repin_base.as_deref(), Some(base.as_str()));
            assert_eq!(
                request.filed_pin,
                Some(crate::exec::Pin {
                    head: "ab".repeat(20),
                    changes: "cd".repeat(32)
                })
            );
            assert_eq!(request.pin.map(|p| p.head), Some(base.clone()));
        }
        other => panic!("{other:?}"),
    }
    // The session reads both pins, and a request never re-pinned carries neither.
    let seen = view(ok(&s1, &json!({ "op": "exec.status", "id": r.id })));
    assert_eq!(seen.repin_base.as_deref(), Some(base.as_str()));
    let (other, _) = requested(ok(&s1, &ask(&["ls"])));
    let json = serde_json::to_value(&other).unwrap();
    assert!(
        json.get("filed_pin").is_none() && json.get("repin_base").is_none(),
        "{json}"
    );
}

#[test]
fn a_begin_with_another_pin_refuses_and_a_decline_carries_its_note() {
    let kb = Kb::new();
    let s1 = kb.ticket("s1", None, "t1");
    let (a, _) = requested(ok(&s1, &ask(&["a"])));
    match ok(
        &kb.op,
        &json!({ "op": "exec.begin", "id": a.id, "runner": "app",
                 "recomputed_pin": { "head": "ab".repeat(20), "changes": "00".repeat(32) } }),
    ) {
        Response::ExecBegun { begun, request } => {
            assert_eq!(begun, "refused");
            assert_eq!(request.refuse_reason.as_deref(), Some("tree_changed"));
        }
        other => panic!("{other:?}"),
    }
    let (b, _) = requested(ok(&s1, &ask(&["b"])));
    let d = view(ok(
        &kb.op,
        &json!({ "op": "exec.decline", "id": b.id, "note": "ask for `make check`" }),
    ));
    assert_eq!(d.note.as_deref(), Some("ask for `make check`"));
    assert_eq!(
        view(ok(&s1, &json!({ "op": "exec.status", "id": b.id }))).state,
        "declined"
    );
    assert_eq!(
        code(
            &kb.op,
            &json!({ "op": "exec.refuse", "id": b.id, "reason": "nope" })
        ),
        ErrorCode::Invalid
    );
}

#[test]
fn a_malformed_request_is_invalid_and_an_unknown_field_is_refused() {
    let kb = Kb::new();
    let s1 = kb.ticket("s1", None, "t1");
    let mut bad = ask(&["--rm"]);
    assert_eq!(code(&s1, &bad), ErrorCode::Invalid);
    bad = ask(&["ls"]);
    bad["target"] = json!("moon");
    assert_eq!(code(&s1, &bad), ErrorCode::Invalid);
    bad = ask(&["ls"]);
    bad["session"] = json!("someone-else");
    assert!(
        serde_json::from_value::<crate::Request>(bad).is_err(),
        "the requester is never a request field"
    );
}

/// The op itself refuses a `git worktree prune` and a container directory the host cannot reach, so
/// no client is trusted to check first — and a refused request files nothing.
#[test]
fn the_op_refuses_a_worktree_prune_and_an_unreachable_directory_and_files_nothing() {
    let kb = Kb::new();
    let s1 = kb.ticket("s1", None, "t1");
    let rows = || {
        kb.db
            .read(|c| {
                Ok(c.query_row("SELECT count(*) FROM exec_requests", [], |r| {
                    r.get::<_, i64>(0)
                })?)
            })
            .unwrap()
    };
    let e = call(
        &s1,
        &ask(&["/usr/bin/git", "-C", "/w/repo", "worktree", "prune"]),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid);
    assert!(
        e.message.contains("git worktree remove <path>"),
        "{}",
        e.message
    );
    let mut far = ask(&["ls"]);
    far["dir"] = json!("/home/vscode/.cargo");
    far["dir_side"] = json!("container");
    let e = call(&s1, &far).unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid);
    assert!(e.message.contains("cannot reach this one"), "{}", e.message);
    assert_eq!(rows(), 0, "a refused request files no row");
    // The same directory run in the container, and a host run under the repos mount, are filed.
    far["target"] = json!("container");
    requested(ok(&s1, &far));
    let mut near = ask(&["ls"]);
    near["dir"] = json!(format!("{}/jkb", jkb_core::exec::CONTAINER_REPOS));
    near["dir_side"] = json!("container");
    requested(ok(&s1, &near));
    assert_eq!(rows(), 2);
}

#[test]
fn a_request_s_topic_is_followed_by_its_requester_alone() {
    let kb = Kb::new();
    let s1 = kb.ticket("s1", None, "t1");
    let s2 = kb.ticket("s2", None, "t2");
    let (r, _) = requested(ok(&s1, &ask(&["make"])));
    ok(
        &kb.op,
        &json!({ "op": "exec.decline", "id": r.id, "note": "ask for `make check`" }),
    );
    let follow = json!({ "op": "exec.follow", "id": r.id, "max": 10 });
    match ok(&s1, &follow) {
        Response::Messages { messages } => {
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0].payload["note"], "ask for `make check`");
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(ok(&kb.op, &follow), Response::Messages { .. }));
    assert_eq!(
        code(&s2, &follow),
        ErrorCode::NotFound,
        "another session's stream"
    );
    // No queue operation reaches the topic, for a session or for the operator.
    for who in [&s1, &s2, &kb.op] {
        for op in [
            json!({ "op": "mq.tail", "topic": r.topic, "limit": 10 }),
            json!({ "op": "mq.group_create", "topic": r.topic, "group": "g" }),
            json!({ "op": "mq.poll", "topic": r.topic, "group": "g", "max": 10 }),
            json!({ "op": "mq.ack", "topic": r.topic, "group": "g", "seq": 1 }),
            json!({ "op": "mq.group_delete", "topic": r.topic, "group": "g" }),
        ] {
            assert_eq!(code(who, &op), ErrorCode::Invalid, "{op}");
        }
    }
    match ok(&kb.op, &json!({ "op": "mq.inspect" })) {
        Response::Topics { topics } => {
            assert!(topics.iter().all(|t| !t.name.starts_with("exec/")));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_session_s_end_expires_its_requests_only_from_the_harness_or_itself() {
    let kb = Kb::new();
    let end = |session: &str, pid: &str| {
        json!({ "op": "session.ended", "session": session, "reason": "exit",
                "pid": pid, "instance": "h" })
    };
    let state = |id: &str| view(ok(&kb.op, &json!({ "op": "exec.status", "id": id }))).state;
    let s1 = kb.ticket("s1", None, "t1");
    let (r, _) = requested(ok(&s1, &ask(&["make"])));
    // Another session's ticket, and an operator-minted grant that is not the container's, record an
    // end for s1 — and cost it nothing.
    ok(&kb.ticket("s2", None, "t2"), &end("s1", "10"));
    let (_, other_grant) = match ok(
        &kb.op,
        &json!({ "op": "role.grant", "role": "coordinator", "agent": "someone" }),
    ) {
        Response::Granted { grant, token } => (grant.id, token),
        other => panic!("{other:?}"),
    };
    ok(&kb.as_token(&other_grant), &end("s1", "10"));
    assert_eq!(state(&r.id), "pending");
    // The container's SessionEnd hook — the real producer, with the container credential — does.
    ok(&kb.as_token(&kb.container), &end("s1", "10"));
    assert_eq!(state(&r.id), "expired");
    // So does the session's own tool call, and the operator.
    let s3 = kb.ticket("s3", None, "t3");
    let (q, _) = requested(ok(&s3, &ask(&["make"])));
    ok(&kb.ticket("s3", None, "t4"), &end("s3", "11"));
    assert_eq!(state(&q.id), "expired");
    let s4 = kb.ticket("s4", None, "t5");
    let (w, _) = requested(ok(&s4, &ask(&["make"])));
    ok(&kb.op, &end("s4", "12"));
    assert_eq!(state(&w.id), "expired");
    // The gone-sweep's `session.gone`, from the container credential, likewise.
    let s5 = kb.ticket("s5", None, "t6");
    let (g, _) = requested(ok(&s5, &ask(&["make"])));
    ok(
        &kb.op,
        &json!({ "op": "session.started", "session": "s5", "source": "startup",
                 "pid": "13", "instance": "h" }),
    );
    ok(
        &kb.as_token(&kb.container),
        &json!({ "op": "session.gone", "session": "s5", "pid": "13", "instance": "h" }),
    );
    assert_eq!(state(&g.id), "expired");
    // ...and its `session.gone_many`, row by row: another session's ticket ends the row but cannot
    // vouch for the end, so the request stays pending; the container credential's does.
    let s6 = kb.ticket("s6", None, "t7");
    let (r6, _) = requested(ok(&s6, &ask(&["make"])));
    let s7 = kb.ticket("s7", None, "t8");
    let (r7, _) = requested(ok(&s7, &ask(&["make"])));
    for (session, pid) in [("s6", "14"), ("s7", "15")] {
        ok(
            &kb.op,
            &json!({ "op": "session.started", "session": session, "source": "startup",
                     "pid": pid, "instance": "h" }),
        );
    }
    ok(
        &kb.ticket("s1", None, "t9"),
        &json!({ "op": "session.gone_many", "rows": [
            { "session": "s6", "pid": "14", "instance": "h" },
        ] }),
    );
    assert_eq!(state(&r6.id), "pending");
    ok(
        &kb.as_token(&kb.container),
        &json!({ "op": "session.gone_many", "rows": [
            { "session": "s7", "pid": "15", "instance": "h" },
        ] }),
    );
    assert_eq!(state(&r7.id), "expired");
}

/// The run-request index (`exec/requests`) is the operator's to keep a group on — the app's live
/// queue — and, under `inbox/`, the container forwarder's: a session, or the container's credential
/// for any other group, is refused every queue operation on it, as on any `exec/` topic, and the
/// hints carry no argv.
#[test]
fn the_request_index_is_read_by_the_operator_alone() {
    let kb = Kb::new();
    let s1 = kb.ticket("s1", None, "t1");
    let container = kb.as_token(&kb.container);
    let topic = jkb_core::exec::INDEX_TOPIC;
    for who in [&s1, &container] {
        for op in [
            json!({ "op": "mq.group_create", "topic": topic, "group": "code-factory" }),
            json!({ "op": "mq.poll", "topic": topic, "group": "code-factory", "max": 10 }),
            json!({ "op": "mq.ack", "topic": topic, "group": "code-factory", "seq": 1 }),
            json!({ "op": "mq.group_delete", "topic": topic, "group": "code-factory" }),
            json!({ "op": "mq.send", "topic": topic, "key": "k", "kind": "exec.changed",
                    "payload": {}, "producer": "p" }),
        ] {
            let c = code(who, &op);
            assert!(
                matches!(c, ErrorCode::Invalid | ErrorCode::Forbidden),
                "{op}: {c:?}"
            );
        }
    }
    ok(
        &kb.op,
        &json!({ "op": "mq.group_create", "topic": topic, "group": "code-factory" }),
    );
    let (r, _) = requested(ok(&s1, &ask(&["make", "secret-arg"])));
    ok(
        &kb.op,
        &json!({ "op": "exec.decline", "id": r.id, "note": "no" }),
    );
    let poll = json!({ "op": "mq.poll", "topic": topic, "group": "code-factory", "max": 10 });
    let messages = match ok(&kb.op, &poll) {
        Response::Messages { messages } => messages,
        other => panic!("{other:?}"),
    };
    let seen: Vec<(Value, Value)> = messages
        .iter()
        .map(|m| (m.payload["id"].clone(), m.payload["state"].clone()))
        .collect();
    assert_eq!(
        seen,
        vec![
            (json!(r.id), json!("pending")),
            (json!(r.id), json!("declined"))
        ]
    );
    assert!(messages
        .iter()
        .all(|m| !m.payload.to_string().contains("secret-arg")));
    // The operator may still not SEND there: only jkb's own record does.
    assert_eq!(
        code(
            &kb.op,
            &json!({ "op": "mq.send", "topic": topic, "key": "k", "kind": "exec.changed",
                     "payload": {}, "producer": "p" })
        ),
        ErrorCode::Invalid
    );
    let seq = messages.last().unwrap().seq;
    ok(
        &kb.op,
        &json!({ "op": "mq.ack", "topic": topic, "group": "code-factory", "seq": seq }),
    );
    match ok(&kb.op, &poll) {
        Response::Messages { messages } => assert!(messages.is_empty()),
        other => panic!("{other:?}"),
    }
    match ok(
        &kb.op,
        &json!({ "op": "mq.group_delete", "topic": topic, "group": "code-factory" }),
    ) {
        Response::GroupDeleted { deleted } => assert!(deleted),
        other => panic!("{other:?}"),
    }
}

/// One hook take: what it handed over (acknowledged, as the hook does once it printed them), and
/// the open requests.
fn take(b: &LocalBackend, session: &str, agent: Option<&str>) -> (Vec<String>, Vec<String>) {
    let (lines, ids, open) = take_unacked(b, session, agent, true);
    if !ids.is_empty() {
        match ok(
            b,
            &json!({ "op": "exec.inbox.ack", "session": session, "ids": ids }),
        ) {
            Response::ExecInboxAcked { count } => assert_eq!(count, ids.len()),
            other => panic!("{other:?}"),
        }
    }
    (lines, open)
}

fn take_unacked(
    b: &LocalBackend,
    session: &str,
    agent: Option<&str>,
    open: bool,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    match ok(
        b,
        &json!({ "op": "exec.inbox.take", "session": session, "agent_id": agent, "open": open }),
    ) {
        Response::ExecInboxTaken { lines, ids, open } => (
            lines,
            ids,
            open.iter().map(crate::exec::OpenRequest::line).collect(),
        ),
        other => panic!("{other:?}"),
    }
}

fn run_to_end(kb: &Kb, id: &str, chunk: &[u8]) {
    use base64::Engine as _;
    ok(
        &kb.op,
        &json!({ "op": "exec.begin", "id": id, "runner": "app",
                        "recomputed_pin": { "head": "ab".repeat(20), "changes": "cd".repeat(32) } }),
    );
    let b64 = base64::engine::general_purpose::STANDARD.encode(chunk);
    ok(
        &kb.op,
        &json!({ "op": "exec.output", "id": id, "runner": "app", "chunk_b64": b64 }),
    );
    ok(
        &kb.op,
        &json!({ "op": "exec.finish", "id": id, "runner": "app", "outcome": "exited",
                        "exit_status": 0, "total_bytes": chunk.len() }),
    );
}

/// The hook's take is the harness's: the container credential and the operator hand a session its
/// results; a ticket — even the session's own — or another grant cannot, so no tool call can swallow a
/// result before it is heard.
#[test]
fn the_inbox_take_is_the_harness_s_alone() {
    let kb = Kb::new();
    let take_op = json!({ "op": "exec.inbox.take", "session": "s1" });
    assert_eq!(
        code(&kb.ticket("s1", None, "t1"), &take_op),
        ErrorCode::Forbidden
    );
    assert_eq!(
        code(
            &kb.ticket("s1", Some(("a1", "implementer")), "t2"),
            &take_op
        ),
        ErrorCode::Forbidden
    );
    let other_grant = match ok(
        &kb.op,
        &json!({ "op": "role.grant", "role": "coordinator", "agent": "someone" }),
    ) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        code(&kb.as_token(&other_grant), &take_op),
        ErrorCode::Forbidden
    );
    take(&kb.as_token(&kb.container), "s1", None);
    take(&kb.op, "s1", None);
    assert_eq!(
        code(
            &kb.op,
            &json!({ "op": "exec.inbox.take", "session": "not a session" })
        ),
        ErrorCode::Invalid
    );
    assert_eq!(
        crate::Request::ExecInboxTake {
            session: "s".into(),
            agent_id: None,
            open: false,
            ends_run: false,
        }
        .permission(),
        OpPermission::Attest
    );
}

/// A session hears its result once: the first take hands over the message, with the warning the run
/// printed; the next finds nothing. A subagent's result waits for that subagent, until it stops.
#[test]
fn a_result_reaches_the_agent_that_filed_it_once() {
    let kb = Kb::new();
    let hook = kb.as_token(&kb.container);
    let (main_req, _) = requested(ok(&kb.ticket("s1", None, "t1"), &ask(&["land"])));
    let (sub_req, _) = requested(ok(
        &kb.ticket("s1", Some(("a1", "implementer")), "t2"),
        &ask(&["check"]),
    ));
    let (lines, open) = take(&hook, "s1", None);
    assert!(lines.is_empty());
    assert_eq!(open.len(), 2, "{open:?}");
    assert!(open[1].contains("running") || open[1].contains("pending"));

    run_to_end(&kb, &main_req.id, b"warning: 1 task is unplanned\nok\n");
    run_to_end(&kb, &sub_req.id, b"done\n");

    let (lines, open) = take(&hook, "s1", None);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with(&format!(
        "[jkb run request] {} finished exit 0",
        main_req.id
    )));
    assert!(
        lines[0].contains("\nwarning: 1 task is unplanned\n"),
        "{}",
        lines[0]
    );
    assert!(open.is_empty());
    assert!(take(&hook, "s1", None).0.is_empty(), "delivered once");
    assert!(take(&hook, "s2", None).0.is_empty(), "another session's");

    let (lines, _) = take(&hook, "s1", Some("a1"));
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].contains("filed by implementer (a1)"),
        "{}",
        lines[0]
    );

    // A subagent that stops before its next tool call: its result becomes the main agent's.
    let (later, _) = requested(ok(
        &kb.ticket("s1", Some(("a2", "implementer")), "t3"),
        &ask(&["again"]),
    ));
    run_to_end(&kb, &later.id, b"x\n");
    assert!(take(&hook, "s1", None).0.is_empty());
    ok(
        &hook,
        &json!({ "op": "attest.release", "session": "s1", "agent_id": "a2" }),
    );
    assert_eq!(take(&hook, "s1", None).0.len(), 1);

    // `exec.status` carries the same message, and reading it delivers nothing.
    let v = view(ok(
        &kb.op,
        &json!({ "op": "exec.status", "id": main_req.id }),
    ));
    assert!(v
        .delivery_text
        .unwrap()
        .contains("warning: 1 task is unplanned"));
}

/// The run-ending call's take (`ends_run`, its `SubagentHandback`'s `PostToolUse`) hands the ending
/// subagent nothing: a result due to it falls to the main agent at once, as at its stop, rather than
/// being leased to a hook whose context goes to an agent that never reads it.
#[test]
fn a_run_ending_take_leaves_the_agents_results_to_the_session() {
    let kb = Kb::new();
    let hook = kb.as_token(&kb.container);
    let (sub_req, _) = requested(ok(
        &kb.ticket("s1", Some(("a1", "implementer")), "t1"),
        &ask(&["check"]),
    ));
    run_to_end(&kb, &sub_req.id, b"done\n");
    assert!(take(&hook, "s1", None).0.is_empty(), "a1's, while it runs");

    match ok(
        &hook,
        &json!({ "op": "exec.inbox.take", "session": "s1", "agent_id": "a1", "ends_run": true }),
    ) {
        Response::ExecInboxTaken { lines, ids, open } => {
            assert!(lines.is_empty() && ids.is_empty() && open.is_empty());
        }
        other => panic!("{other:?}"),
    }
    let (lines, _) = take(&hook, "s1", None);
    assert_eq!(lines.len(), 1, "the session hears it: {lines:?}");
    assert!(lines[0].contains(&sub_req.id), "{}", lines[0]);
    assert!(take(&hook, "s1", Some("a1")).0.is_empty(), "delivered once");
}

/// An inbox is honoured only from whoever may vouch for the session — never from another session's
/// ticket — and no listing carries its token.
#[test]
fn an_inbox_is_set_only_by_the_harness_or_the_session_and_never_listed() {
    let kb = Kb::new();
    let start = |session: &str, pid: &str| {
        json!({ "op": "session.started", "session": session, "source": "startup",
                "pid": pid, "instance": "h#b/ns",
                "inbox": { "socket": "/tmp/cc-socks/9.sock", "token": "sekrit-token" } })
    };
    ok(&kb.ticket("s2", None, "t1"), &start("s1", "10"));
    ok(&kb.ticket("s1", None, "t2"), &start("s1", "11"));
    ok(&kb.as_token(&kb.container), &start("s3", "12"));
    let rows = match ok(&kb.op, &json!({ "op": "session.list", "all": true })) {
        Response::ClaudeSessions { sessions, .. } => sessions,
        other => panic!("{other:?}"),
    };
    let has = |s: &str, pid: &str| {
        rows.iter()
            .find(|r| r.session == s && r.pid == pid)
            .unwrap()
            .inbox
    };
    assert!(
        !has("s1", "10"),
        "another session's ticket cannot point s1's results anywhere"
    );
    assert!(has("s1", "11"));
    assert!(has("s3", "12"));
    let listed = serde_json::to_string(&rows).unwrap();
    assert!(!listed.contains("sekrit"), "{listed}");
    let targets = kb
        .db
        .read(|c| jkb_core::claude_session::inbox_targets(c, "s1", "h#b"))
        .unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].inbox.token(), "sekrit-token");
    // A malformed inbox is dropped, and the start still recorded.
    ok(
        &kb.op,
        &json!({ "op": "session.started", "session": "s4", "source": "startup", "pid": "13",
                 "instance": "h", "inbox": { "socket": "relative", "token": "t" } }),
    );
    assert_eq!(
        kb.db
            .read(|c| jkb_core::claude_session::holders(c, "s4"))
            .unwrap()
            .iter()
            .map(|h| h.has_inbox)
            .collect::<Vec<_>>(),
        vec![false]
    );
    // A request's debug form never shows the token.
    let r: crate::Request = serde_json::from_value(start("s1", "1")).unwrap();
    assert!(!format!("{r:?}").contains("sekrit"));
}

/// A row an ordinary hook event created — its `SessionStart` lost, or sent under another pid — carries
/// the event's inbox, under the same gate as a start's; a later event without one keeps it; and the
/// forwarder's claim finds it as a target.
#[test]
fn a_row_an_event_created_carries_its_inbox_and_the_forwarder_finds_it() {
    let kb = Kb::new();
    ok(
        &kb.op,
        &json!({ "op": "mq.topic_create", "topic": jkb_core::notify::TOPIC }),
    );
    let event = |session: &str, pid: &str, inbox: bool| {
        let mut e = json!({ "op": "notify.event", "session": session, "event": "tool_finished",
                            "tool": "Bash", "owner": pid, "instance": "h#b/pid:[1]" });
        if inbox {
            e["inbox"] = json!({ "socket": format!("/tmp/cc-socks/{pid}.sock"), "token": "tok" });
        }
        e
    };
    let fwd = kb.as_token(&kb.container);
    ok(&kb.ticket("s2", None, "t1"), &event("s1", "9", true));
    ok(&fwd, &event("s1", "10", true));
    ok(&fwd, &event("s1", "10", false));
    let has = |pid: &str| {
        let pid = pid.to_owned();
        kb.db
            .read(|c| jkb_core::claude_session::holders(c, "s1"))
            .unwrap()
            .into_iter()
            .find(|h| h.pid == pid)
            .unwrap()
            .has_inbox
    };
    assert!(
        !has("9"),
        "another session's ticket cannot point s1's results anywhere"
    );
    assert!(
        has("10"),
        "the event's inbox, kept by the event without one"
    );

    let (r, _) = requested(ok(&kb.ticket("s1", None, "t2"), &ask(&["land"])));
    run_to_end(&kb, &r.id, b"ok\n");
    assert_eq!(due_ids(&fwd, "h#b"), vec![r.id.clone()]);
    let targets = match ok(
        &fwd,
        &json!({ "op": "exec.inbox.claim", "id": r.id, "instance": "h#b", "lease_ms": 30000 }),
    ) {
        Response::ExecInboxClaimed { targets, .. } => targets,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        targets
            .iter()
            .map(|t| t.socket.as_str())
            .collect::<Vec<_>>(),
        vec!["/tmp/cc-socks/10.sock"]
    );
}

/// A take whose reply never reached the session — the hook's client gave up after the daemon
/// committed it, or the hook died before printing — is handed over again once the hook's lease
/// lapses; without `open`, nothing but the take is computed.
#[test]
fn a_lost_take_is_handed_over_again_and_open_is_listed_only_when_asked() {
    let kb = Kb::new();
    let hook = kb.as_token(&kb.container);
    let (r, _) = requested(ok(&kb.ticket("s1", None, "t1"), &ask(&["land"])));
    let (_, _, open) = take_unacked(&hook, "s1", None, false);
    assert!(open.is_empty(), "not asked for");
    let (_, _, open) = take_unacked(&hook, "s1", None, true);
    assert_eq!(open.len(), 1);
    run_to_end(&kb, &r.id, b"ok\n");
    let (lines, ids, _) = take_unacked(&hook, "s1", None, false);
    assert_eq!((lines.len(), ids), (1, vec![r.id.clone()]));
    // The reply is lost: nothing is acknowledged. Held for the lease, then handed over again.
    assert!(take_unacked(&hook, "s1", None, false).0.is_empty());
    let n = crate::exec::id(&r.id).unwrap();
    kb.db
        .write_txn("t", move |c, _| {
            c.execute(
                "UPDATE exec_delivery SET lease_until = 0 WHERE request_id = ?1",
                [n],
            )?;
            Ok(())
        })
        .unwrap();
    let (lines, _) = take(&hook, "s1", None);
    assert_eq!(lines.len(), 1, "handed over again after the lease");
    assert!(
        take(&hook, "s1", None).0.is_empty(),
        "acknowledged: delivered"
    );
}

/// Session `s1`'s process `pid` registers its inbox in container boot `h#b`, as the managed
/// `SessionStart` hook does with the container's credential.
fn start_inbox(kb: &Kb, pid: &str, token: &str) {
    ok(
        &kb.as_token(&kb.container),
        &json!({ "op": "session.started", "session": "s1", "source": "startup", "pid": pid,
                 "instance": "h#b/pid:[1]",
                 "inbox": { "socket": format!("/tmp/cc-socks/{pid}.sock"), "token": token } }),
    );
}

fn due_ids(b: &LocalBackend, instance: &str) -> Vec<String> {
    match ok(
        b,
        &json!({ "op": "exec.inbox.due", "instance": instance, "max": 10 }),
    ) {
        Response::ExecInboxDue { ids } => ids,
        other => panic!("{other:?}"),
    }
}

/// The forwarder's ops are the harness's, as the hook's take is: a claim hands out an inbox token, so
/// no ticket — not even the session's own — and no other grant may sweep, claim or report.
#[test]
fn the_forwarder_s_ops_are_the_harness_s_alone() {
    let kb = Kb::new();
    let other_grant = match ok(
        &kb.op,
        &json!({ "op": "role.grant", "role": "coordinator", "agent": "someone" }),
    ) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    let ops = [
        json!({ "op": "exec.inbox.due", "instance": "h#b", "max": 10 }),
        json!({ "op": "exec.inbox.claim", "id": "exec-1", "instance": "h#b", "lease_ms": 30000 }),
        json!({ "op": "exec.inbox.report", "id": "exec-1", "ok": true }),
    ];
    for op in &ops {
        for who in [
            kb.ticket("s1", None, "t1"),
            kb.ticket("s1", Some(("a1", "implementer")), "t2"),
            kb.as_token(&other_grant),
        ] {
            assert_eq!(code(&who, op), ErrorCode::Forbidden, "{op}");
        }
        let r: crate::Request = serde_json::from_value(op.clone()).unwrap();
        assert_eq!(r.permission(), OpPermission::Attest, "{op}");
    }
    assert!(due_ids(&kb.as_token(&kb.container), "h#b").is_empty());
    assert!(due_ids(&kb.op, "h#b").is_empty());
    for bad in ["h", "h/ns", "#b", "h#", "h#b/pid:[1]", "h#b#c", "h#b\n"] {
        assert_eq!(
            code(
                &kb.op,
                &json!({ "op": "exec.inbox.due", "instance": bad, "max": 1 })
            ),
            ErrorCode::Invalid,
            "{bad:?}"
        );
    }
    // A sweep is a read (it only settles expiries); a claim and a report are keyed for resend.
    let due: crate::Request = serde_json::from_value(ops[0].clone()).unwrap();
    assert!(!due.mutates());
    for op in &ops[1..] {
        let r: crate::Request = serde_json::from_value(op.clone()).unwrap();
        assert!(r.mutates(), "{op}");
    }
}

/// The forwarder's round: a due result is claimed with its message and the session's inbox targets in
/// the forwarder's boot, newest first; while the claim holds, nobody else is handed it; reported
/// posted, it is delivered, and neither the hook nor another sweep hands it over again.
#[test]
fn a_forwarder_claims_a_due_result_and_reports_it_posted() {
    let kb = Kb::new();
    let fwd = kb.as_token(&kb.container);
    let (r, _) = requested(ok(&kb.ticket("s1", None, "t1"), &ask(&["land"])));
    start_inbox(&kb, "10", "older-token");
    start_inbox(&kb, "11", "newer-token");
    assert!(due_ids(&fwd, "h#b").is_empty(), "still pending");
    run_to_end(&kb, &r.id, b"warning: 1 task is unplanned\nok\n");
    assert_eq!(due_ids(&fwd, "h#b"), vec![r.id.clone()]);
    assert!(
        due_ids(&fwd, "h#other").is_empty(),
        "another container's boot"
    );

    let claim =
        json!({ "op": "exec.inbox.claim", "id": r.id, "instance": "h#b", "lease_ms": 30000 });
    assert_eq!(
        code(
            &fwd,
            &json!({ "op": "exec.inbox.claim", "id": r.id, "instance": "h#other", "lease_ms": 30000 })
        ),
        ErrorCode::NotFound
    );
    let (text, targets) = match ok(&fwd, &claim) {
        Response::ExecInboxClaimed { text, targets } => (text, targets),
        other => panic!("{other:?}"),
    };
    assert!(
        text.starts_with(&format!("[jkb run request] {} finished exit 0", r.id)),
        "{text}"
    );
    assert!(text.contains("\nwarning: 1 task is unplanned\n"), "{text}");
    let tokens: Vec<&str> = targets.iter().map(|t| t.token.as_str()).collect();
    assert_eq!(tokens, vec!["newer-token", "older-token"]);
    assert_eq!(targets[0].socket, "/tmp/cc-socks/11.sock");
    let debug = format!(
        "{:?}",
        Response::ExecInboxClaimed {
            text: String::new(),
            targets: targets.clone()
        }
    );
    assert!(!debug.contains("newer-token"), "{debug}");

    assert_eq!(code(&fwd, &claim), ErrorCode::NotFound, "claimed already");
    assert!(
        take(&kb.as_token(&kb.container), "s1", None).0.is_empty(),
        "the hook leaves a live claim to its holder"
    );
    match ok(
        &fwd,
        &json!({ "op": "exec.inbox.report", "id": r.id, "ok": true }),
    ) {
        Response::ExecInboxReported { reported } => assert!(reported),
        other => panic!("{other:?}"),
    }
    match ok(
        &fwd,
        &json!({ "op": "exec.inbox.report", "id": r.id, "ok": true }),
    ) {
        Response::ExecInboxReported { reported } => assert!(!reported, "delivered once"),
        other => panic!("{other:?}"),
    }
    assert!(due_ids(&fwd, "h#b").is_empty());
    let n = crate::exec::id(&r.id).unwrap();
    let d = kb
        .db
        .read(move |c| jkb_core::exec_delivery::get(c, n))
        .unwrap()
        .unwrap();
    assert_eq!(d.via, Some(jkb_core::exec_delivery::Via::Socket));
}

/// A post every target refused is reported failed, with why: the row waits for the hook, or for the
/// session to come back with a newer inbox.
#[test]
fn a_failed_post_is_recorded_and_left_to_the_hook() {
    let kb = Kb::new();
    let fwd = kb.as_token(&kb.container);
    let (r, _) = requested(ok(&kb.ticket("s1", None, "t1"), &ask(&["land"])));
    start_inbox(&kb, "10", "tok");
    run_to_end(&kb, &r.id, b"ok\n");
    ok(
        &fwd,
        &json!({ "op": "exec.inbox.claim", "id": r.id, "instance": "h#b", "lease_ms": 30000 }),
    );
    match ok(
        &fwd,
        &json!({ "op": "exec.inbox.report", "id": r.id, "ok": false,
                 "error": "/tmp/cc-socks/10.sock: connection refused" }),
    ) {
        Response::ExecInboxReported { reported } => assert!(reported),
        other => panic!("{other:?}"),
    }
    let n = crate::exec::id(&r.id).unwrap();
    let d = kb
        .db
        .read(move |c| jkb_core::exec_delivery::get(c, n))
        .unwrap()
        .unwrap();
    assert_eq!(d.state, jkb_core::exec_delivery::DeliveryState::Failed);
    assert_eq!(
        d.last_error.as_deref(),
        Some("/tmp/cc-socks/10.sock: connection refused")
    );
    assert!(due_ids(&fwd, "h#b").is_empty(), "no newer inbox");
    assert_eq!(take(&fwd, "s1", None).0.len(), 1, "the hook delivers it");
}

/// The container's credential keeps its forwarder's `inbox/` group on the run-request index — and no
/// other group there, and no group on any other `exec/` topic; a ticket keeps none.
#[test]
fn the_container_keeps_only_its_inbox_groups_on_the_request_index() {
    let kb = Kb::new();
    let container = kb.as_token(&kb.container);
    let topic = jkb_core::exec::INDEX_TOPIC;
    ok(
        &container,
        &json!({ "op": "mq.group_create", "topic": topic, "group": "inbox/h" }),
    );
    let (r, _) = requested(ok(
        &kb.ticket("s1", None, "t1"),
        &ask(&["make", "secret-arg"]),
    ));
    let poll = json!({ "op": "mq.poll", "topic": topic, "group": "inbox/h", "max": 10 });
    let messages = match ok(&container, &poll) {
        Response::Messages { messages } => messages,
        other => panic!("{other:?}"),
    };
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].payload["id"], json!(r.id));
    assert!(!messages[0].payload.to_string().contains("secret-arg"));
    ok(
        &container,
        &json!({ "op": "mq.ack", "topic": topic, "group": "inbox/h", "seq": messages[0].seq }),
    );
    let s1 = kb.ticket("s1", None, "t2");
    for (who, op) in [
        (
            &s1,
            json!({ "op": "mq.group_create", "topic": topic, "group": "inbox/h" }),
        ),
        (
            &s1,
            json!({ "op": "mq.poll", "topic": topic, "group": "inbox/h", "max": 10 }),
        ),
        (
            &container,
            json!({ "op": "mq.group_create", "topic": topic, "group": "inboxes" }),
        ),
        (
            &container,
            json!({ "op": "mq.group_create", "topic": "exec/1", "group": "inbox/h" }),
        ),
        (
            &container,
            json!({ "op": "mq.poll", "topic": "exec/1", "group": "inbox/h", "max": 10 }),
        ),
        (
            &container,
            json!({ "op": "mq.send", "topic": topic, "key": "k", "kind": "exec.changed",
                    "payload": {}, "producer": "p" }),
        ),
    ] {
        let c = code(who, &op);
        assert!(
            matches!(c, ErrorCode::Invalid | ErrorCode::Forbidden),
            "{op}: {c:?}"
        );
    }
    match ok(
        &container,
        &json!({ "op": "mq.group_delete", "topic": topic, "group": "inbox/h" }),
    ) {
        Response::GroupDeleted { deleted } => assert!(deleted),
        other => panic!("{other:?}"),
    }
}

/// `exec.list {session}`: the operator reads one session's requests; a session naming another reads
/// nothing of it (an empty page, as `exec.status` answers another's request `not_found`); a
/// malformed id is refused.
#[test]
fn a_list_by_session_holds_to_whose_requests_the_reader_may_read() {
    let kb = Kb::new();
    let s1 = kb.ticket("s1", None, "t1");
    let s2 = kb.ticket("s2", None, "t2");
    let (a, _) = requested(ok(&s1, &ask(&["a"])));
    requested(ok(&s2, &ask(&["b"])));
    let ids = |r: Response| match r {
        Response::ExecRequests { requests, .. } => {
            requests.into_iter().map(|v| v.id).collect::<Vec<_>>()
        }
        other => panic!("{other:?}"),
    };
    assert_eq!(
        ids(ok(&kb.op, &json!({ "op": "exec.list", "session": "s1" }))),
        vec![a.id.clone()]
    );
    assert_eq!(
        ids(ok(&s1, &json!({ "op": "exec.list", "session": "s1" }))),
        vec![a.id.clone()]
    );
    assert!(
        ids(ok(&s2, &json!({ "op": "exec.list", "session": "s1" }))).is_empty(),
        "another session's requests do not exist for it"
    );
    assert_eq!(
        code(
            &kb.op,
            &json!({ "op": "exec.list", "session": "not a session" })
        ),
        ErrorCode::Invalid
    );
}

/// A design with a span over "Keep it strict.", edited to "very strict" after the version returned:
/// (design, span, the version before the edit).
fn design_with_an_edited_span(db: &Db) -> (String, String, String) {
    db.write_txn("t", |c, m| {
        use jkb_core::design;
        let d = design::create(
            c,
            m,
            "jkb",
            "The parser",
            "Keep it strict. Never guess.",
            &jkb_core::design::Author::operator(),
        )?;
        let base = design::read(c, &d.uid)?.version.token();
        let w = design::add_span(
            c,
            m,
            &d.uid,
            &base,
            "Keep it strict.",
            None,
            design::Reviewer::Operator,
            &jkb_core::design::Author::operator(),
        )?;
        let read_at = design::read(c, &d.uid)?.version.token();
        design::edit(
            c,
            m,
            &d.uid,
            &read_at,
            &design::Edit::Replace {
                find: "strict".into(),
                occurrence: None,
                with: "very strict".into(),
            },
            &jkb_core::design::Author::operator(),
        )?;
        Ok((d.uid, w.span.unwrap_or_default(), read_at))
    })
    .unwrap()
}

/// `exec.describe`: each span, design and task uid the argv names — as an argument or a
/// `--flag=value` — resolved exactly as written: the span's design, its words in the version the
/// command names and now, its state; a task's title and phase. A token naming nothing is absent. Held
/// to whose requests the reader may read.
#[test]
fn a_description_resolves_the_references_an_argv_names() {
    let kb = Kb::new();
    let task = match ok(
        &kb.op,
        &json!({ "op": "task.add", "text": "Land the parser" }),
    ) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    let (design, span, read_at) = design_with_an_edited_span(&kb.db);
    let s1 = kb.ticket("s1", None, "t1");
    let (approve, _) = requested(ok(
        &s1,
        &ask(&[
            "jkb",
            "design",
            "approve",
            &span,
            &format!("--base={read_at}"),
        ]),
    ));
    let (land, _) = requested(ok(
        &s1,
        &ask(&[
            "jkb",
            "task",
            "land",
            &task,
            "--onto",
            "fleet/x",
            "task:nope",
            &design,
        ]),
    ));
    let describe =
        |b: &LocalBackend, id: &str| match ok(b, &json!({ "op": "exec.describe", "id": id })) {
            Response::ExecDescribed { description } => description,
            other => panic!("{other:?}"),
        };

    let d = describe(&kb.op, &approve.id);
    assert_eq!(d.id, approve.id);
    assert_eq!(d.spans.len(), 1);
    let s = &d.spans[0];
    assert_eq!(
        (s.uid.as_str(), s.design.as_str(), s.design_title.as_str()),
        (span.as_str(), design.as_str(), "The parser")
    );
    assert_eq!(s.state, "PROPOSED");
    assert_eq!(s.text, "Keep it very strict.");
    assert_eq!(s.at.len(), 1);
    assert_eq!(s.at[0].version, read_at);
    assert_eq!(
        s.at[0].text.as_deref(),
        Some("Keep it strict."),
        "the words at the request's version, which changed since"
    );
    assert!(d.tasks.is_empty() && d.designs.is_empty());
    assert_eq!(
        d.approve,
        Some(crate::exec::ApproveRef {
            span: span.clone(),
            base: read_at.clone(),
        }),
        "the server's strict `jkb design approve` grammar"
    );

    let wire = serde_json::to_value(ok(
        &kb.op,
        &json!({ "op": "exec.describe", "id": approve.id }),
    ))
    .unwrap();
    assert_eq!(wire["result"], "exec_described", "what @jkb/core decodes");
    assert_eq!(wire["description"]["spans"][0]["at"][0]["version"], read_at);
    assert_eq!(wire["description"]["approve"]["span"], span);

    let d = describe(&s1, &land.id);
    assert!(d.spans.is_empty());
    assert_eq!(d.approve, None);
    assert_eq!(d.tasks.len(), 1, "task:nope names nothing: {:?}", d.tasks);
    assert_eq!(d.tasks[0].uid, task);
    assert_eq!(d.tasks[0].title, "Land the parser");
    assert_eq!(d.tasks[0].status.as_deref(), Some("open"));
    assert_eq!(d.tasks[0].phase.as_deref(), Some("design"));
    assert_eq!(d.designs.len(), 1);
    assert_eq!(d.designs[0].title, "The parser");

    let s2 = kb.ticket("s2", None, "t2");
    assert_eq!(
        code(&s2, &json!({ "op": "exec.describe", "id": land.id })),
        ErrorCode::NotFound
    );
    assert_eq!(
        code(
            &kb.as_token(&kb.container),
            &json!({ "op": "exec.describe", "id": land.id })
        ),
        ErrorCode::Forbidden
    );
    assert_eq!(
        code(&kb.op, &json!({ "op": "exec.describe", "id": "exec-999" })),
        ErrorCode::NotFound
    );
}

// ---- an approval in Design ends the requests it answers ------------------------------------------

/// A design with one span over "Keep it strict." naming `reviewer`: `(design, span)`.
fn design_with_a_span(db: &Db, reviewer: jkb_core::design::Reviewer) -> (String, String) {
    db.write_txn("t", move |c, m| {
        use jkb_core::design;
        let d = design::create(
            c,
            m,
            "jkb",
            "The parser",
            "Keep it strict. Never guess.",
            &jkb_core::design::Author::operator(),
        )?;
        let base = design::read(c, &d.uid)?.version.token();
        let w = design::add_span(
            c,
            m,
            &d.uid,
            &base,
            "Keep it strict.",
            None,
            reviewer,
            &jkb_core::design::Author::operator(),
        )?;
        Ok((d.uid, w.span.unwrap_or_default()))
    })
    .unwrap()
}

fn token_of(db: &Db, design: &str) -> String {
    let d = design.to_owned();
    db.read(move |c| jkb_core::design::read(c, &d))
        .unwrap()
        .version
        .token()
}

/// `b` approves `span` at the version read now: the span's state and the warnings.
fn approve_on(b: &LocalBackend, db: &Db, design: &str, span: &str) -> (String, Vec<String>) {
    let now = token_of(db, design);
    match ok(
        b,
        &json!({ "op": "design.approve", "span": span, "base": now }),
    ) {
        Response::DesignSpan { span, warnings } => (span.state, warnings),
        other => panic!("{other:?}"),
    }
}

fn state_of(b: &LocalBackend, id: &str) -> crate::exec::ExecView {
    view(ok(b, &json!({ "op": "exec.status", "id": id })))
}

fn span_state(db: &Db, design: &str, span: &str) -> String {
    let (d, s) = (design.to_owned(), span.to_owned());
    db.read(move |c| jkb_core::design::spans(c, &d))
        .unwrap()
        .into_iter()
        .find(|v| v.uid == s)
        .unwrap()
        .state
        .as_str()
        .to_owned()
}

fn undo_last(db: &Db) -> jkb_core::Result<usize> {
    db.write_txn("operator", jkb_core::undo::undo_last)
}

/// `design.approve` by the operator ends the pending `jkb design approve` request for the span —
/// the requester reads it declined with the note — and leaves one for another span pending. Done
/// again on the already-approved span, it ends a request made since.
#[test]
fn approving_in_design_declines_the_pending_request_for_the_span() {
    let kb = Kb::new();
    let (design, span) = design_with_a_span(&kb.db, jkb_core::design::Reviewer::Operator);
    let s1 = kb.ticket("s1", None, "t1");
    let read_at = token_of(&kb.db, &design);
    let (mine, _) = requested(ok(
        &s1,
        &ask(&["jkb", "design", "approve", &span, "--base", &read_at]),
    ));
    let (other, _) = requested(ok(
        &s1,
        &ask(&["jkb", "design", "approve", "span:0", "--base", &read_at]),
    ));
    let (state, warnings) = approve_on(&kb.op, &kb.db, &design, &span);
    assert_eq!((state.as_str(), warnings.len()), ("APPROVED", 0));
    let ended = state_of(&s1, &mine.id);
    assert_eq!(ended.state, "declined");
    assert_eq!(
        ended.note.as_deref(),
        Some(jkb_core::exec::APPROVED_IN_DESIGN)
    );
    assert_eq!(state_of(&s1, &other.id).state, "pending");

    // Already approved: the approval is answered as it is, and still ends a request made since.
    let (again, _) = requested(ok(
        &s1,
        &ask(&["jkb", "design", "approve", &span, "--base=", &read_at]),
    ));
    let (later, _) = requested(ok(
        &s1,
        &ask(&[
            "jkb",
            "design",
            "approve",
            &span,
            &format!("--base={read_at}"),
        ]),
    ));
    approve_on(&kb.op, &kb.db, &design, &span);
    assert_eq!(state_of(&s1, &later.id).state, "declined");
    assert_eq!(
        state_of(&s1, &again.id).state,
        "pending",
        "`--base=` with an empty value is not the grammar"
    );
}

/// `design.approve_selection` over exactly a span's words approves that span, and ends its requests.
#[test]
fn approving_a_selection_declines_the_request_for_the_span_it_approves() {
    let kb = Kb::new();
    let (design, span) = design_with_a_span(&kb.db, jkb_core::design::Reviewer::Operator);
    let s1 = kb.ticket("s1", None, "t1");
    let read_at = token_of(&kb.db, &design);
    let (mine, _) = requested(ok(
        &s1,
        &ask(&["jkb", "design", "approve", &span, "--base", &read_at]),
    ));
    match ok(
        &kb.op,
        &json!({ "op": "design.approve_selection", "uid": design, "base": read_at,
                 "find": "Keep it strict." }),
    ) {
        Response::DesignSpan { span: s, warnings } => {
            assert_eq!(s.uid, span);
            assert!(warnings.is_empty(), "{warnings:?}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(state_of(&s1, &mine.id).state, "declined");
}

/// Declining is the operator's alone: a Claude session approving a span that names Claude ends
/// nothing.
#[test]
fn a_claude_approval_declines_nothing() {
    let kb = Kb::new();
    let (design, span) = design_with_a_span(&kb.db, jkb_core::design::Reviewer::Claude);
    let s1 = kb.ticket("s1", None, "t1");
    let read_at = token_of(&kb.db, &design);
    let (mine, _) = requested(ok(
        &s1,
        &ask(&["jkb", "design", "approve", &span, "--base", &read_at]),
    ));
    let s2 = kb.ticket("s2", None, "t2");
    let (state, _) = approve_on(&s2, &kb.db, &design, &span);
    assert_eq!(state, "APPROVED");
    assert_eq!(state_of(&s1, &mine.id).state, "pending");
}

/// An operator approval that answers no request is undone by `jkb undo` even while another
/// session's request is overdue: nothing it did touched `exec_requests`.
#[test]
fn undo_takes_back_an_approval_made_beside_an_overdue_request() {
    let kb = Kb::new();
    let (design, span) = design_with_a_span(&kb.db, jkb_core::design::Reviewer::Operator);
    let overdue = kb
        .db
        .write_txn("t", |c, m| {
            let r = jkb_core::exec::Requester {
                session: "s9".to_owned(),
                agent_type: None,
                agent_id: None,
                role: "implementer".to_owned(),
                task: None,
            };
            let a = jkb_core::exec::Ask {
                target: jkb_core::exec::ExecTarget::Host,
                dir: "/w".to_owned(),
                dir_side: jkb_core::exec::ExecTarget::Host,
                argv: vec!["make".to_owned()],
                reason: "build".to_owned(),
                pin: None,
                timeout_ms: None,
            };
            jkb_core::exec::request(c, m, &r, &a, 1)
        })
        .unwrap()
        .row
        .id;
    approve_on(&kb.op, &kb.db, &design, &span);
    assert_eq!(span_state(&kb.db, &design, &span), "APPROVED");
    undo_last(&kb.db).expect("the approval is undoable");
    assert_eq!(span_state(&kb.db, &design, &span), "PROPOSED");
    let row = kb
        .db
        .read(move |c| jkb_core::exec::get(c, overdue))
        .unwrap()
        .unwrap();
    assert_eq!(
        row.state,
        jkb_core::exec::ExecState::Pending,
        "nothing swept it"
    );
}

/// An operator approval that declined a request is still undoable: the decline was its own
/// transaction, which a bare undo reaches past. The approval is taken back; the decline stays —
/// a declined request has no undo, and its requester has been told.
#[test]
fn undo_takes_back_an_approval_that_declined_a_request_and_the_decline_stays() {
    let kb = Kb::new();
    let (design, span) = design_with_a_span(&kb.db, jkb_core::design::Reviewer::Operator);
    let s1 = kb.ticket("s1", None, "t1");
    let read_at = token_of(&kb.db, &design);
    let (mine, _) = requested(ok(
        &s1,
        &ask(&["jkb", "design", "approve", &span, "--base", &read_at]),
    ));
    approve_on(&kb.op, &kb.db, &design, &span);
    assert_eq!(state_of(&s1, &mine.id).state, "declined");
    undo_last(&kb.db).expect("the approval is undoable");
    assert_eq!(span_state(&kb.db, &design, &span), "PROPOSED");
    assert_eq!(state_of(&s1, &mine.id).state, "declined");
}

/// A decline that fails leaves the approval standing, and says so as a warning.
#[test]
fn a_failed_decline_leaves_the_approval_approved() {
    let kb = Kb::new();
    let (design, span) = design_with_a_span(&kb.db, jkb_core::design::Reviewer::Operator);
    let s1 = kb.ticket("s1", None, "t1");
    let read_at = token_of(&kb.db, &design);
    let (mine, _) = requested(ok(
        &s1,
        &ask(&["jkb", "design", "approve", &span, "--base", &read_at]),
    ));
    kb.db
        .write_txn("t", |c, _| {
            c.execute_batch(
                "CREATE TEMP TRIGGER no_moves BEFORE UPDATE ON exec_requests \
                 BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    let (state, warnings) = approve_on(&kb.op, &kb.db, &design, &span);
    assert_eq!(state, "APPROVED");
    assert_eq!(span_state(&kb.db, &design, &span), "APPROVED");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains(&span) && warnings[0].contains("refused by the test"),
        "{warnings:?}"
    );
    assert_eq!(state_of(&s1, &mine.id).state, "pending");
}

/// `exec.withdraw` is asking's class, so every role that may ask may withdraw — and only what its own
/// session asked for: a subagent's request is its session's, another session's does not exist for it,
/// and the operator and a grant's holder, which name no session, are refused.
#[test]
fn a_session_withdraws_only_its_own_pending_request() {
    let w: crate::Request =
        serde_json::from_value(json!({ "op": "exec.withdraw", "id": "exec-1" })).unwrap();
    assert_eq!(w.permission(), OpPermission::ExecRequest);
    assert!(w.mutates());

    let kb = Kb::new();
    let imp = kb.ticket("s1", Some(("ag1", "implementer")), "t1");
    let (r, _) = requested(ok(&imp, &ask(&["./scripts/check.sh"])));
    let withdraw = json!({ "op": "exec.withdraw", "id": r.id });

    let other = kb.ticket("s2", None, "t2");
    assert_eq!(code(&other, &withdraw), ErrorCode::NotFound);
    let e = call(&kb.op, &withdraw).unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden);
    assert!(e.message.contains("decline"), "{e:?}");
    let grant = kb.as_token(&kb.container);
    assert_eq!(code(&grant, &withdraw), ErrorCode::Forbidden);
    assert_eq!(
        view(ok(&kb.op, &json!({ "op": "exec.status", "id": r.id }))).state,
        "pending"
    );

    // The session's main agent withdraws its subagent's request: they share the session.
    let main = kb.ticket("s1", None, "t3");
    let gone = view(ok(&main, &withdraw));
    assert_eq!(gone.state, "expired");
    assert_eq!(gone.expire_reason.as_deref(), Some("withdrawn"));
    let seen = view(ok(&imp, &json!({ "op": "exec.status", "id": r.id })));
    assert!(
        seen.delivery_text
            .as_deref()
            .is_some_and(|t| t.contains("expired: you withdrew it")),
        "{seen:?}"
    );
    assert_eq!(code(&main, &withdraw), ErrorCode::Stale);
}

/// A re-ask with another pin supersedes the session's pending request, and the wire says why.
#[test]
fn a_re_ask_with_a_new_pin_supersedes_and_says_so_on_the_wire() {
    let kb = Kb::new();
    let s1 = kb.ticket("s1", None, "t1");
    let (old, _) = requested(ok(&s1, &ask(&["git", "push"])));
    let mut again = ask(&["git", "push"]);
    again["pin"]["changes"] = json!("ef".repeat(32));
    let (new, folded) = requested(ok(&s1, &again));
    assert!(!folded);
    let was = view(ok(&kb.op, &json!({ "op": "exec.status", "id": old.id })));
    assert_eq!(
        (was.state.as_str(), was.expire_reason.as_deref()),
        ("expired", Some("superseded"))
    );
    assert_eq!(
        was.note.as_deref(),
        Some(format!("superseded by {}", new.id).as_str())
    );
}

fn chain_ask() -> Value {
    let pin = json!({ "head": "ab".repeat(20), "changes": "cd".repeat(32) });
    json!({ "op": "exec.chain.request", "reason": "pull, install, pin",
            "steps": [
                { "target": "host", "dir": "/w/repo", "dir_side": "host",
                  "argv": ["/usr/bin/git", "pull", "--ff-only"], "pin": pin },
                { "target": "host", "dir": "/w/repo", "dir_side": "host",
                  "argv": ["make", "install"], "pin_mode": "base", "timeout_ms": 600_000 },
            ] })
}

fn chain_of(r: Response) -> crate::exec::chain::ChainView {
    match r {
        Response::ExecChainRequested { chain, .. } | Response::ExecChain { chain } => chain,
        other => panic!("{other:?}"),
    }
}

/// A session files a chain and reads only its own; only the operator approves, declines or stops
/// one; a `base` step's pin is the approval's, and the steps begin only in order.
#[test]
fn a_chain_is_filed_by_a_session_and_answered_by_the_operator_alone() {
    for (op, class) in [
        (
            json!({ "op": "exec.chain.approve", "id": "exec-chain-1" }),
            OpPermission::Admin,
        ),
        (
            json!({ "op": "exec.chain.decline", "id": "exec-chain-1", "note": "n" }),
            OpPermission::Admin,
        ),
        (
            json!({ "op": "exec.chain.stop", "id": "exec-chain-1" }),
            OpPermission::Admin,
        ),
        (chain_ask(), OpPermission::ExecRequest),
        (
            json!({ "op": "exec.chain.withdraw", "id": "exec-chain-1" }),
            OpPermission::ExecRequest,
        ),
        (
            json!({ "op": "exec.chain.status", "id": "exec-chain-1" }),
            OpPermission::Read,
        ),
    ] {
        let r: crate::Request = serde_json::from_value(op.clone()).unwrap();
        assert_eq!(r.permission(), class, "{op}");
    }

    let kb = Kb::new();
    assert_eq!(code(&kb.op, &chain_ask()), ErrorCode::Forbidden);
    let imp = kb.ticket("s1", Some(("ag1", "implementer")), "t1");
    let c = chain_of(ok(&imp, &chain_ask()));
    assert_eq!(c.state, "pending");
    assert_eq!(c.steps.len(), 2);
    assert_eq!(c.steps[1].pin_mode.as_deref(), Some("base"));
    assert_eq!(c.steps[1].chain.as_deref(), Some(c.id.as_str()));
    assert!(c.steps[1].pin.is_none());

    // Unknown fields in a step are refused.
    let mut bad = chain_ask();
    bad["steps"][0]["shell"] = json!(true);
    assert!(serde_json::from_value::<crate::Request>(bad).is_err());

    let other = kb.ticket("s2", None, "t2");
    let status = json!({ "op": "exec.chain.status", "id": c.id });
    assert_eq!(code(&other, &status), ErrorCode::NotFound);
    let b = "ef".repeat(20);
    let approve = json!({ "op": "exec.chain.approve", "id": c.id, "base_sha": b,
                          "base_pins": [{ "pos": 2, "pin": { "head": b, "changes": "01".repeat(32) } }] });
    assert_eq!(code(&imp, &approve), ErrorCode::Forbidden);
    let a = chain_of(ok(&kb.op, &approve));
    assert_eq!(a.state, "approved");
    assert_eq!(a.base_sha.as_deref(), Some(b.as_str()));
    assert_eq!(
        a.steps[1].pin.as_ref().map(|p| p.head.as_str()),
        Some(b.as_str())
    );

    // Step 2 before step 1: refused as stale, consuming nothing.
    let begin2 = json!({ "op": "exec.begin", "id": a.steps[1].id, "runner": "app",
                         "recomputed_pin": { "head": b, "changes": "01".repeat(32) } });
    assert_eq!(code(&kb.op, &begin2), ErrorCode::Stale);
    // A step is never declined alone.
    let decline_step = json!({ "op": "exec.decline", "id": a.steps[0].id, "note": "n" });
    assert_eq!(code(&kb.op, &decline_step), ErrorCode::Invalid);

    let mine = chain_of(ok(&imp, &status));
    assert!(mine.delivery_text.is_some());
    let stopped = chain_of(ok(&kb.op, &json!({ "op": "exec.chain.stop", "id": c.id })));
    assert_eq!(stopped.state, "stopped");
    assert_eq!(stopped.stop_reason.as_deref(), Some("operator_stopped"));
    assert!(stopped.steps.iter().all(|s| s.state == "not_run"));
}
