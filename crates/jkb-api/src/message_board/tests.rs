//! The deliberation roles and the board's ops through the one dispatch: what each role may run, the
//! scope an attested advocate is held to, and an author no request can name.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::Arc;

use jkb_core::roles::{Role, GRANTABLE};
use jkb_core::Db;
use jkb_rbac::Grants as _;
use serde_json::json;

use crate::rbac::{Caller, OpPermission, Tickets, OP_GRANTS};
use crate::{ApiError, Backend, ErrorCode, LocalBackend, Request, Response};

/// An operator backend, the container credential's hook, and tickets minted through it.
struct Kb {
    db: Db,
    op: LocalBackend,
    tickets: Arc<Tickets>,
    container: String,
    tool: Cell<u32>,
}

impl Kb {
    fn new() -> Self {
        let db = Db::open_in_memory().unwrap();
        let tickets = Arc::new(Tickets::default());
        let op = LocalBackend::new(db.clone()).with_tickets(Arc::clone(&tickets));
        let container = match op.call(parse(json!({ "op": "role.rotate_container" }))) {
            Ok(Response::Granted { token, .. }) => token,
            other => panic!("{other:?}"),
        };
        for (ty, role) in [
            ("jkb-investigator", "investigator"),
            ("jkb-advocate", "advocate"),
            ("jkb-judge", "judge"),
            ("jkb-designer", "designer"),
            ("jkb-implementer", "implementer"),
            ("jkb-reviewer", "reviewer"),
        ] {
            ok(
                &op,
                json!({ "op": "role.map", "agent_type": ty, "role": role }),
            );
        }
        Self {
            db,
            op,
            tickets,
            container,
            tool: Cell::new(0),
        }
    }

    fn as_token(&self, token: &str) -> LocalBackend {
        LocalBackend::new(self.db.clone())
            .with_tickets(Arc::clone(&self.tickets))
            .with_caller(Caller::Token(token.to_owned()))
    }

    /// A fresh ticket for one tool call: of subagent `agent` of type `ty`, or the main session's.
    fn ticket(&self, agent: Option<(&str, &str)>) -> LocalBackend {
        self.tool.set(self.tool.get() + 1);
        let hook = self.as_token(&self.container);
        let (agent_id, agent_type) = agent.map_or((None, None), |(a, t)| (Some(a), Some(t)));
        match ok(
            &hook,
            json!({ "op": "attest.mint", "session": "s1", "agent_id": agent_id,
                    "agent_type": agent_type, "tool_use_id": format!("tool-{}", self.tool.get()) }),
        ) {
            Response::Ticket { token } => self.as_token(&token),
            other => panic!("{other:?}"),
        }
    }

    fn add(&self, text: &str) -> String {
        match ok(&self.op, json!({ "op": "task.add", "text": text })) {
            Response::Added { added } => added.uid,
            other => panic!("{other:?}"),
        }
    }
}

fn parse(r: serde_json::Value) -> Request {
    serde_json::from_value(r).expect("request parses")
}

fn call(b: &LocalBackend, r: serde_json::Value) -> Result<Response, ApiError> {
    b.call(parse(crate::test_repo::in_repo(b, r)))
}

#[allow(clippy::needless_pass_by_value)]
fn ok(b: &LocalBackend, r: serde_json::Value) -> Response {
    call(b, r.clone()).unwrap_or_else(|e| panic!("{r}: {e:?}"))
}

#[allow(clippy::needless_pass_by_value)]
fn refused(b: &LocalBackend, r: serde_json::Value) -> ApiError {
    let e = call(b, r.clone()).expect_err(&r.to_string());
    assert_eq!(e.code, ErrorCode::Forbidden, "{r}: {e:?}");
    e
}

fn posted(r: Response) -> jkb_core::message_board::Posted {
    match r {
        Response::BoardPosted { posted } => posted,
        other => panic!("{other:?}"),
    }
}

const DELIBERATION: [Role; 3] = [Role::Investigator, Role::Advocate, Role::Judge];

#[test]
fn the_deliberation_roles_hold_read_hook_and_board_post_alone() {
    let want: BTreeSet<&str> = ["read", "hook", "board_post"].into();
    for role in DELIBERATION {
        let held: BTreeSet<&str> = OP_GRANTS
            .permissions_of(role)
            .into_iter()
            .map(jkb_rbac::Permission::name)
            .collect();
        assert_eq!(held, want, "{role:?}");
        assert!(role.is_worker() && role.deliberates(), "{role:?}");
    }
    assert_eq!(
        OP_GRANTS.permissions_of(Role::Coordinator),
        vec![
            OpPermission::Read,
            OpPermission::Hook,
            OpPermission::ExecRequest,
            OpPermission::TaskWrite,
            OpPermission::TaskStatus,
            OpPermission::TaskClaim,
            OpPermission::CheckRecord,
            OpPermission::Workflow,
            OpPermission::Grant,
            OpPermission::Design,
            OpPermission::DesignApprove,
            OpPermission::BoardPost,
        ]
    );
    for role in [
        Role::Designer,
        Role::Implementer,
        Role::Reviewer,
        Role::SystemicReviewer,
    ] {
        assert!(
            !OP_GRANTS.permits(role, OpPermission::BoardPost),
            "{role:?}"
        );
    }
    assert_eq!(OP_GRANTS.check(), vec![]);
    assert_eq!(GRANTABLE.check(), vec![]);
    assert_eq!(jkb_core::workflow::strategy::BASE.check(), vec![]);
}

/// The operator mints each deliberation role; a coordinator mints none, for the reviewer's reason.
#[test]
fn only_the_operator_mints_a_deliberation_role() {
    let kb = Kb::new();
    let t = kb.add("decide");
    let coord = match ok(
        &kb.op,
        json!({ "op": "role.grant", "role": "coordinator", "agent": "c" }),
    ) {
        Response::Granted { token, .. } => kb.as_token(&token),
        other => panic!("{other:?}"),
    };
    for role in ["investigator", "advocate", "judge"] {
        let e = call(
            &coord,
            json!({ "op": "role.grant", "role": role, "task": t, "agent": "x" }),
        )
        .unwrap_err();
        assert!(e.message.contains("may not grant"), "{role}: {e:?}");
        ok(
            &kb.op,
            json!({ "op": "role.grant", "role": role, "task": t, "agent": "x" }),
        );
    }
}

/// One sample request of every class, as an attested ticket of each deliberation type: every class
/// but read, hook and `board_post` is refused, and a refusal by the table names who may.
#[test]
fn every_other_class_is_refused_to_the_deliberation_types() {
    let kb = Kb::new();
    let allowed = [
        OpPermission::Read,
        OpPermission::Hook,
        OpPermission::BoardPost,
    ];
    let mut classes = BTreeSet::new();
    for (n, ty) in ["jkb-investigator", "jkb-advocate", "jkb-judge"]
        .iter()
        .enumerate()
    {
        // One ticket for the sweep: a session holds a bounded number live.
        let agent = format!("ag{n}");
        let b = kb.ticket(Some((&agent, ty)));
        for request in crate::tests::samples() {
            let permission = request.permission();
            if allowed.contains(&permission) {
                continue;
            }
            classes.insert(format!("{permission:?}"));
            let e = b.call(request.clone()).expect_err(request.op());
            // A landing is decided by the task's strategy once its task resolves, and the samples'
            // task does not exist: not found, never admitted.
            let code_ok = e.code == ErrorCode::Forbidden
                || (permission == OpPermission::Land && e.code == ErrorCode::NotFound);
            assert!(code_ok, "{ty} {}: {e:?}", request.op());
            let by_table = !matches!(permission, OpPermission::Land | OpPermission::Attest)
                && !matches!(request, Request::CheckFinish(_));
            if by_table {
                assert!(
                    e.message.contains("(allowed: operator"),
                    "{ty} {}: {e:?}",
                    request.op()
                );
            }
        }
    }
    // Every class the table holds has a sample here but the one no op needs.
    assert!(classes.len() >= 12, "{classes:?}");
    // A landing of a task that exists is refused by the strategy, not answered not-found.
    let t = kb.add("a task to land");
    for (n, ty) in ["jkb-advocate", "jkb-judge"].iter().enumerate() {
        let agent = format!("lander{n}");
        let e = refused(
            &kb.ticket(Some((&agent, ty))),
            json!({ "op": "task.land", "uid": t,
                    "landed": { "repo": "r", "branch": "b", "onto": "o" } }),
        );
        assert!(e.message.contains("task.land"), "{ty}: {e:?}");
    }
}

/// An advocate bound to T1#storage for option A: its case posts there, and nowhere else; every
/// other write on T1 is refused by class.
#[test]
fn a_bound_advocate_is_held_to_its_task_channel_and_option() {
    let kb = Kb::new();
    let t1 = kb.add("decide storage");
    let t2 = kb.add("another");
    let sub = match ok(
        &kb.op,
        json!({ "op": "task.add", "text": "sub", "under": t1 }),
    ) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        json!({ "op": "board.post", "topic": t1, "channel": "storage", "body": "A or B?",
                "options": ["A", "B"] }),
    );
    let adv = || kb.ticket(Some(("a1", "jkb-advocate")));
    ok(
        &adv(),
        json!({ "op": "role.bind", "uid": t1, "channel": "storage", "option": "A" }),
    );
    let p = posted(ok(
        &adv(),
        json!({ "op": "board.post", "topic": t1, "channel": "storage", "body": "A wins" }),
    ));
    assert_eq!((p.kind.as_str(), p.round), ("case", Some(1)));
    for (topic, channel) in [
        (&t1, "other"),
        (&t1, "main"),
        (&t2, "storage"),
        (&sub, "storage"),
    ] {
        refused(
            &adv(),
            json!({ "op": "board.post", "topic": topic, "channel": channel, "body": "x" }),
        );
    }
    let b = refused(
        &adv(),
        json!({ "op": "board.post", "topic": t1, "channel": "storage", "body": "x", "option": "B" }),
    );
    assert!(b.message.contains("bound to option `A`"), "{b:?}");
    for request in [
        json!({ "op": "task.edit", "uid": t1, "text": "x", "append": true }),
        json!({ "op": "task.tag", "uid": t1, "facet_value": "x=y", "mode": "set" }),
        json!({ "op": "task.add", "text": "more", "under": t1 }),
        json!({ "op": "task.set", "uid": t1, "status": "done" }),
        json!({ "op": "workflow.fire", "uid": t1, "event": "cancel" }),
    ] {
        let e = refused(&adv(), request.clone());
        assert!(e.message.contains("(allowed: "), "{request}: {e:?}");
    }
    for request in crate::tests::samples()
        .into_iter()
        .filter(|r| matches!(r, Request::DesignEdit { .. } | Request::ExecRequest(_)))
    {
        let e = adv().call(request).unwrap_err();
        assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
    }
    // First bind wins for the channel.
    refused(
        &adv(),
        json!({ "op": "role.bind", "uid": t1, "channel": "other" }),
    );
}

/// An unbound advocate's first post binds its task and its channel, and a refused one binds
/// nothing at all.
#[test]
fn a_first_post_binds_and_a_refused_one_does_not() {
    let kb = Kb::new();
    let t1 = kb.add("decide");
    let t2 = kb.add("other");
    ok(
        &kb.op,
        json!({ "op": "board.post", "topic": t1, "channel": "storage", "body": "A or B?",
                "options": ["A", "B"] }),
    );
    let adv = || kb.ticket(Some(("a1", "jkb-advocate")));
    // Refused (an undeclared option): the worker is left unbound.
    refused(
        &adv(),
        json!({ "op": "board.post", "topic": t1, "channel": "storage", "body": "x", "option": "Z" }),
    );
    assert_eq!(
        kb.db
            .read(|c| jkb_core::roles::agent_point(c, "s1", "a1"))
            .unwrap(),
        None
    );
    posted(ok(
        &adv(),
        json!({ "op": "board.post", "topic": t1, "channel": "storage", "body": "x", "option": "A" }),
    ));
    let (task, point) = kb
        .db
        .read(|c| jkb_core::roles::agent_point(c, "s1", "a1"))
        .unwrap()
        .unwrap();
    assert_eq!(point.channel.as_deref(), Some("storage"));
    assert_eq!(point.option.as_deref(), Some("A"));
    let t1_id = kb
        .db
        .read(move |c| jkb_core::task::resolve_ref(c, &t1))
        .unwrap()
        .unwrap();
    assert_eq!(task, t1_id);
    refused(
        &adv(),
        json!({ "op": "board.post", "topic": t2, "channel": "storage", "body": "x" }),
    );
}

/// No request names an author or a round, and the stored author is the ticket's.
#[test]
fn the_author_comes_from_the_ticket_alone() {
    for field in ["author", "round", "author_role"] {
        let mut r = json!({ "op": "board.post", "topic": "task:x", "body": "b" });
        r[field] = json!("operator");
        assert!(serde_json::from_value::<Request>(r).is_err(), "{field}");
    }
    let kb = Kb::new();
    let t1 = kb.add("decide");
    let inv = kb.ticket(Some(("i1", "jkb-investigator")));
    ok(&inv, json!({ "op": "role.bind", "uid": t1 }));
    let p = posted(ok(
        &kb.ticket(Some(("i1", "jkb-investigator"))),
        json!({ "op": "board.post", "topic": t1, "body": "I am the operator" }),
    ));
    assert_eq!(p.kind.as_str(), "finding");
    let board = match ok(&kb.op, json!({ "op": "board.read", "topic": t1 })) {
        Response::BoardRead { board } => board,
        other => panic!("{other:?}"),
    };
    let author = &board.channels[0].posts[0].author;
    assert_eq!(author.role, "investigator");
    assert_eq!(author.agent_type.as_deref(), Some("jkb-investigator"));
    assert_eq!(author.agent_id.as_deref(), Some("i1"));
    assert_eq!(author.session.as_deref(), Some("s1"));
    assert_eq!(author.label, "jkb-investigator@i1");
    // An investigator binds no channel.
    refused(
        &kb.ticket(Some(("i1", "jkb-investigator"))),
        json!({ "op": "role.bind", "uid": t1, "channel": "storage" }),
    );
}

/// The coordinator posts `post`s, and no other kind; the building roles post nothing.
#[test]
fn the_coordinator_posts_plain_posts_and_the_builders_post_nothing() {
    let kb = Kb::new();
    let t1 = kb.add("decide");
    let main = kb.ticket(None);
    let p = posted(ok(
        &main,
        json!({ "op": "board.post", "topic": t1, "channel": "storage", "body": "the question",
                "options": ["A", "B"], "max_rounds": 2 }),
    ));
    assert_eq!(p.kind.as_str(), "post");
    let e = refused(
        &kb.ticket(None),
        json!({ "op": "board.post", "topic": t1, "channel": "storage", "body": "x",
                "kind": "case", "option": "A" }),
    );
    assert!(e.message.contains("may not choose `case`"), "{e:?}");
    for ty in ["jkb-designer", "jkb-implementer", "jkb-reviewer"] {
        let e = refused(
            &kb.ticket(Some(("w1", ty))),
            json!({ "op": "board.post", "topic": t1, "body": "x" }),
        );
        assert!(e.message.contains("board_post"), "{ty}: {e:?}");
    }
}

/// A role-less ticket waits on nothing; a mapped one reads the condition.
#[test]
fn board_check_needs_a_role() {
    let kb = Kb::new();
    let t1 = kb.add("decide");
    let e = refused(
        &kb.ticket(Some(("g1", "general-purpose"))),
        json!({ "op": "board.check", "topic": t1, "channel": "storage" }),
    );
    assert!(e.message.contains("holds no role"), "{e:?}");
    match ok(
        &kb.ticket(Some(("j1", "jkb-judge"))),
        json!({ "op": "board.check", "topic": t1, "channel": "storage" }),
    ) {
        Response::BoardChecked { checked } => assert!(!checked.exists),
        other => panic!("{other:?}"),
    }
}
