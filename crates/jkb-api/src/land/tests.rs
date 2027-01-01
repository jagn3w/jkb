//! `staging.land`: who may ask, which targets a landing may take, what the strategy and the review
//! gate admit, one landing per repository — each refusal pinned with every other condition met — and
//! what the land runner's finish records.

use std::sync::Arc;

use base64::Engine as _;

use jkb_core::Db;
use serde_json::{json, Value};

use crate::exec::ExecView;
use crate::rbac::{Caller, Tickets};
use crate::{ApiError, Backend, ErrorCode, LocalBackend, Response};

const HEAD: &str = "abababababababababababababababababababab";
const OLD: &str = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
const BOOT: &str = "box#b1";

fn call(b: &LocalBackend, r: &Value) -> Result<Response, ApiError> {
    b.call(serde_json::from_value(crate::test_repo::in_repo(b, r.clone())).expect("request parses"))
}

fn ok(b: &LocalBackend, r: &Value) -> Response {
    call(b, r).unwrap_or_else(|e| panic!("{r}: {e:?}"))
}

fn refused(b: &LocalBackend, r: &Value, code: ErrorCode) -> ApiError {
    let e = call(b, r).expect_err(&r.to_string());
    assert_eq!(e.code, code, "{r}: {e:?}");
    e
}

struct Kb {
    db: Db,
    op: LocalBackend,
    tickets: Arc<Tickets>,
    container: String,
    tool: std::cell::Cell<u32>,
}

impl Kb {
    /// A knowledge base whose land runner has polled (`exec.land.due`) just now, so admission is what
    /// a test of `staging.land` tests.
    fn new() -> Self {
        let kb = Self::with_no_runner();
        kb.poll();
        kb
    }

    /// One no land runner has ever polled.
    fn with_no_runner() -> Self {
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
            tool: std::cell::Cell::new(0),
        }
    }

    fn as_token(&self, token: &str) -> LocalBackend {
        LocalBackend::new(self.db.clone())
            .with_tickets(Arc::clone(&self.tickets))
            .with_caller(Caller::Token(token.to_owned()))
    }

    /// The land runner's poll, its check-in.
    fn poll(&self) {
        ok(
            &self.runner(),
            &json!({ "op": "exec.land.due", "instance": BOOT, "max": 8 }),
        );
    }

    /// The container credential itself: the land runner's.
    fn runner(&self) -> LocalBackend {
        self.as_token(&self.container)
    }

    /// One tool call of `session`'s main agent, or of its subagent `agent` of type `kind`.
    fn ticket(&self, session: &str, agent: Option<(&str, &str)>) -> LocalBackend {
        self.tool.set(self.tool.get() + 1);
        let token = match ok(
            &self.runner(),
            &json!({ "op": "attest.mint", "session": session,
                     "agent_id": agent.map(|a| a.0), "agent_type": agent.map(|a| a.1),
                     "tool_use_id": format!("t{}", self.tool.get()) }),
        ) {
            Response::Ticket { token } => token,
            other => panic!("{other:?}"),
        };
        self.as_token(&token)
    }

    /// A coordinator session's main agent, for one call.
    fn coordinator(&self) -> LocalBackend {
        self.ticket("s1", None)
    }

    /// A task on branch `b` of repo `r`, started onto `onto` under `strategy`.
    fn task(&self, text: &str, strategy: &str, onto: &str) -> String {
        let uid = match ok(&self.op, &json!({ "op": "task.add", "text": text })) {
            Response::Added { added } => added.uid,
            other => panic!("{other:?}"),
        };
        ok(
            &self.op,
            &json!({ "op": "workflow.set", "uid": uid, "strategy": strategy }),
        );
        ok(
            &self.op,
            &json!({ "op": "task.start", "uid": uid, "take": { "owner": "box:1" },
                     "place": { "branch": "b", "repo": "t", "onto": onto } }),
        );
        uid
    }

    /// A round of `severity` findings on branch `b`, recorded against `head`.
    fn round(&self, name: &str, severity: &str, head: &str) {
        let ns = format!("repos/t/codereviews/{name}");
        ok(
            &self.op,
            &json!({ "op": "task.review_file", "run": { "reviewers": 1, "returned": 1 }, "ns": ns,
                     "findings": [{ "severity": severity, "summary": "a finding", "file": "x.rs" }] }),
        );
        ok(
            &self.op,
            &json!({ "op": "task.review_record", "repo": "t", "branch": "b", "sha": head,
                     "findings": ns }),
        );
    }

    /// A clean round of `head`.
    fn approve(&self, head: &str) {
        self.tool.set(self.tool.get() + 1);
        self.round(&format!("clean-{head}-{}", self.tool.get()), "nit", head);
    }

    fn status_of(&self, uid: &str) -> String {
        let u = uid.to_owned();
        self.db
            .read(move |c| {
                let id = jkb_core::item::id_for_uid(c, &u)?.unwrap();
                Ok(jkb_core::item::get(c, id)?
                    .unwrap()
                    .status
                    .unwrap_or_default())
            })
            .unwrap()
    }

    fn pending_landings(&self) -> usize {
        self.db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT count(*) FROM exec_requests WHERE kind = 'land'",
                    [],
                    |r| r.get::<_, i64>(0),
                )?)
            })
            .unwrap()
            .try_into()
            .unwrap()
    }
}

fn land(onto: &str) -> Value {
    json!({ "op": "staging.land", "repo": "t", "branch": "b", "onto": onto,
            "repo_dir": "/home/vscode/repos/t", "head": HEAD })
}

fn requested(r: Response) -> ExecView {
    match r {
        Response::ExecRequested { request, folded } => {
            assert!(!folded);
            request
        }
        other => panic!("{other:?}"),
    }
}

fn view(r: Response) -> ExecView {
    match r {
        Response::ExecRequest { request } => request,
        other => panic!("{other:?}"),
    }
}

/// Everything admits: one autonomous task on `b`, started onto `staging`, with a clean round of HEAD.
fn landable() -> (Kb, String) {
    let kb = Kb::new();
    let uid = kb.task("work", "autonomous", "staging");
    kb.approve(HEAD);
    (kb, uid)
}

#[test]
fn a_coordinator_lands_under_a_strategy_that_lets_it_and_the_row_is_a_pending_landing() {
    let (kb, uid) = landable();
    let r = requested(ok(&kb.coordinator(), &land("staging")));
    assert_eq!(r.kind, "land");
    assert_eq!(r.state, "pending");
    assert_eq!(r.session, "s1");
    assert_eq!(r.role, "coordinator");
    assert_eq!(r.target, "container");
    let l = r.land.unwrap();
    assert_eq!(
        (l.branch.as_str(), l.onto.as_str(), l.head.as_str()),
        ("b", "staging", HEAD)
    );
    assert_eq!(l.tasks.len(), 1);
    assert_eq!(l.tasks[0].uid, uid);
    assert_eq!(l.tasks[0].strategy, "autonomous");
    assert_eq!(l.script_blake3, jkb_core::exec::land::script_blake3());
    // The requester reads it as its own.
    let id = r.id.clone();
    assert_eq!(
        view(ok(
            &kb.coordinator(),
            &json!({ "op": "exec.status", "id": id })
        ))
        .kind,
        "land"
    );
}

#[test]
fn with_no_land_runner_alive_an_admitted_landing_is_refused_and_nothing_is_queued() {
    let kb = Kb::with_no_runner();
    kb.task("work", "autonomous", "staging");
    kb.approve(HEAD);
    let e = refused(&kb.coordinator(), &land("staging"), ErrorCode::Stale);
    assert!(e.message.contains("no land runner"), "{e:?}");
    assert!(e.message.contains("merge queue"), "{e:?}");
    assert_eq!(kb.pending_landings(), 0);
    // Once the runner checks in, the same ask queues.
    kb.poll();
    requested(ok(&kb.coordinator(), &land("staging")));
}

#[test]
fn admission_refuses_before_the_runner_check_does() {
    let kb = Kb::with_no_runner();
    kb.task("work", "design-reviewed", "staging");
    kb.approve(HEAD);
    let e = refused(&kb.coordinator(), &land("staging"), ErrorCode::Forbidden);
    assert!(e.message.contains("design-reviewed"), "{e:?}");
    assert!(!e.message.contains("land runner"), "{e:?}");
    assert_eq!(kb.pending_landings(), 0);
}

#[test]
fn a_coordinator_is_refused_where_only_the_operator_lands_and_nothing_is_queued() {
    let kb = Kb::new();
    kb.task("work", "design-reviewed", "staging");
    kb.approve(HEAD);
    let e = refused(&kb.coordinator(), &land("staging"), ErrorCode::Forbidden);
    assert!(e.message.contains("design-reviewed"), "{e:?}");
    assert_eq!(kb.pending_landings(), 0);
    // The operator lands it with the same op.
    requested(ok(&kb.op, &land("staging")));
}

#[test]
fn one_task_whose_strategy_does_not_let_the_coordinator_land_refuses_the_whole_landing() {
    let (kb, _) = landable();
    kb.task("second", "coordinated", "staging");
    kb.approve(HEAD);
    let e = refused(&kb.coordinator(), &land("staging"), ErrorCode::Forbidden);
    assert!(e.message.contains("coordinated"), "{e:?}");
    assert_eq!(kb.pending_landings(), 0);
}

#[test]
fn only_a_coordinator_session_s_main_agent_or_the_operator_may_ask() {
    let (kb, uid) = landable();
    // A subagent, of any type.
    for kind in ["implementer", "reviewer"] {
        let sub = kb.ticket("s1", Some(("ag1", kind)));
        let e = refused(&sub, &land("staging"), ErrorCode::Forbidden);
        assert!(e.message.contains("subagent"), "{kind}: {e:?}");
    }
    // ...even one whose type the operator mapped to `coordinator`, unbound: it holds the coordinator
    // role and no task, so only its being a subagent refuses it.
    ok(
        &kb.op,
        &json!({ "op": "role.map", "agent_type": "lead", "role": "coordinator" }),
    );
    let sub = kb.ticket("s1", Some(("ag9", "lead")));
    let e = refused(&sub, &land("staging"), ErrorCode::Forbidden);
    assert!(e.message.contains("is a subagent"), "{e:?}");
    assert_eq!(kb.pending_landings(), 0);
    // A grant held to the task.
    let token = match ok(
        &kb.op,
        &json!({ "op": "role.grant", "role": "coordinator", "task": uid, "agent": "c" }),
    ) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    refused(&kb.as_token(&token), &land("staging"), ErrorCode::Forbidden);
    // An unscoped grant names no session, and neither does the container credential.
    let token = match ok(
        &kb.op,
        &json!({ "op": "role.grant", "role": "coordinator", "agent": "c2" }),
    ) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    let e = refused(&kb.as_token(&token), &land("staging"), ErrorCode::Forbidden);
    assert!(e.message.contains("names no session"), "{e:?}");
    refused(&kb.runner(), &land("staging"), ErrorCode::Forbidden);
    assert_eq!(kb.pending_landings(), 0);
    // With every other condition met, the coordinator is admitted.
    requested(ok(&kb.coordinator(), &land("staging")));
}

/// A task whose workflow is parked (landed, or cancelled) is picked back up by the operator alone: a
/// coordinator's landing of it is refused, everything else admitting it.
#[test]
fn a_parked_workflow_refuses_the_coordinator_s_landing() {
    let (kb, uid) = landable();
    ok(
        &kb.op,
        &json!({ "op": "workflow.fire", "uid": uid, "event": "override", "to": "cancelled",
                 "reason": "parked for the test" }),
    );
    // Still open and still started onto `staging`: only the parked workflow is in the way.
    ok(
        &kb.op,
        &json!({ "op": "task.set", "uid": uid, "status": "in_progress" }),
    );
    let e = refused(&kb.coordinator(), &land("staging"), ErrorCode::Forbidden);
    assert!(e.message.contains("parked at `cancelled`"), "{e:?}");
    assert_eq!(kb.pending_landings(), 0);
    // The operator is not held to it.
    requested(ok(&kb.op, &land("staging")));
}

#[test]
fn the_head_being_landed_needs_a_clean_last_round_of_its_own() {
    // No round at all.
    let kb = Kb::new();
    kb.task("work", "autonomous", "staging");
    let e = refused(&kb.coordinator(), &land("staging"), ErrorCode::Forbidden);
    assert!(e.message.contains("No review has been recorded"), "{e:?}");
    // The operator is held to it too: the queue jkb runs asks no reviewer itself.
    refused(&kb.op, &land("staging"), ErrorCode::Forbidden);

    // A clean round of an older head.
    let kb = Kb::new();
    kb.task("work", "autonomous", "staging");
    kb.approve(OLD);
    let e = refused(&kb.coordinator(), &land("staging"), ErrorCode::Forbidden);
    assert!(
        e.message.contains("no reviewer saw the commits since"),
        "{e:?}"
    );

    // A last round of this head with a must-fix.
    let kb = Kb::new();
    kb.task("work", "autonomous", "staging");
    kb.round("m", "must-fix", HEAD);
    let e = refused(&kb.coordinator(), &land("staging"), ErrorCode::Forbidden);
    assert!(e.message.contains("must-fix"), "{e:?}");
    assert_eq!(kb.pending_landings(), 0);

    // The operator's waiver of exactly this head admits it.
    let kb = Kb::new();
    let uid = kb.task("work", "autonomous", "staging");
    ok(
        &kb.op,
        &json!({ "op": "task.review_waive", "uid": uid, "sha": HEAD }),
    );
    requested(ok(&kb.coordinator(), &land("staging")));
}

#[test]
fn a_landing_never_targets_a_default_or_protected_branch_in_any_case() {
    for onto in ["main", "Main", "MASTER", "develop", "Trunk"] {
        let kb = Kb::new();
        kb.task("work", "autonomous", onto);
        kb.approve(HEAD);
        let e = refused(&kb.coordinator(), &land(onto), ErrorCode::Forbidden);
        assert!(e.message.contains("protected"), "{onto}: {e:?}");
        // Not even the operator.
        refused(&kb.op, &land(onto), ErrorCode::Forbidden);
    }
    // A branch the operator protected, asked for in another case.
    let kb = Kb::new();
    kb.task("work", "autonomous", "Release");
    kb.approve(HEAD);
    requested(ok(&kb.coordinator(), &land("Release")));
    let kb = Kb::new();
    kb.task("work", "autonomous", "Release");
    kb.approve(HEAD);
    match ok(
        &kb.op,
        &json!({ "op": "repo.protect", "repo": "t", "branch": "release" }),
    ) {
        Response::RepoProtected { protected, .. } => assert_eq!(protected, ["release"]),
        other => panic!("{other:?}"),
    }
    let e = refused(&kb.coordinator(), &land("Release"), ErrorCode::Forbidden);
    assert!(e.message.contains("protected"), "{e:?}");
    // Only the operator protects.
    refused(
        &kb.coordinator(),
        &json!({ "op": "repo.protect", "repo": "t", "branch": "staging" }),
        ErrorCode::Forbidden,
    );
}

/// The repository's protected set is read in any ASCII case of its key: protected through `T`,
/// `release` is `t`'s, and `staging.land` in `t` refuses it (review round 2 of the land guard).
#[test]
fn a_branch_protected_through_another_case_of_the_key_is_protected() {
    let kb = Kb::new();
    kb.task("work", "autonomous", "release");
    kb.approve(HEAD);
    match ok(
        &kb.op,
        &json!({ "op": "repo.protect", "repo": "T", "branch": "release" }),
    ) {
        Response::RepoProtected { protected, .. } => assert_eq!(protected, ["release"]),
        other => panic!("{other:?}"),
    }
    let e = refused(&kb.coordinator(), &land("release"), ErrorCode::Forbidden);
    assert!(e.message.contains("is protected in t"), "{e:?}");
}

#[test]
fn a_landing_targets_a_canonical_local_branch_other_than_its_own_and_no_task_s() {
    for onto in [
        "refs/heads/staging",
        "origin/staging",
        "tags/v1",
        "HEAD",
        "a..b",
        "x.lock",
        "-D",
    ] {
        let (kb, _) = landable();
        refused(&kb.coordinator(), &land(onto), ErrorCode::Invalid);
    }
    let (kb, _) = landable();
    let e = refused(&kb.coordinator(), &land("b"), ErrorCode::Forbidden);
    assert!(e.message.contains("the branch being landed"), "{e:?}");
    let e = refused(&kb.coordinator(), &land("B"), ErrorCode::Forbidden);
    assert!(e.message.contains("the branch being landed"), "{e:?}");
    let e = refused(&kb.coordinator(), &land("task/x"), ErrorCode::Forbidden);
    assert!(e.message.contains("session branch"), "{e:?}");
    // Another task's work branch.
    let other = match ok(&kb.op, &json!({ "op": "task.add", "text": "other" })) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        &json!({ "op": "task.start", "uid": other, "take": { "owner": "box:1" },
                 "place": { "branch": "work-2", "repo": "t" } }),
    );
    let e = refused(&kb.coordinator(), &land("work-2"), ErrorCode::Forbidden);
    assert!(e.message.contains("work branch"), "{e:?}");
    assert_eq!(kb.pending_landings(), 0);
}

#[test]
fn a_landing_goes_only_where_every_task_on_the_branch_was_started_onto() {
    // A target no task recorded.
    let (kb, _) = landable();
    let e = refused(&kb.coordinator(), &land("elsewhere"), ErrorCode::Forbidden);
    assert!(e.message.contains("was started onto `staging`"), "{e:?}");
    // Two tasks recorded onto two targets.
    let (kb, _) = landable();
    kb.task("second", "autonomous", "staging-2");
    kb.approve(HEAD);
    let e = refused(&kb.coordinator(), &land("staging"), ErrorCode::Forbidden);
    assert!(e.message.contains("staging-2"), "{e:?}");
    // A branch no task records.
    let kb = Kb::new();
    let e = refused(&kb.op, &land("staging"), ErrorCode::Forbidden);
    assert!(e.message.contains("nothing to land"), "{e:?}");
}

#[test]
fn one_landing_per_repository_and_the_refusal_names_the_holder() {
    let (kb, _) = landable();
    let first = requested(ok(&kb.coordinator(), &land("staging")));
    let e = refused(&kb.coordinator(), &land("staging"), ErrorCode::Stale);
    assert!(e.message.contains(&first.id), "{e:?}");
    // The operator declines the queued one: the slot is free again.
    ok(
        &kb.op,
        &json!({ "op": "exec.decline", "id": first.id, "note": "not tonight" }),
    );
    requested(ok(&kb.coordinator(), &land("staging")));
}

fn claim(kb: &Kb, id: &str) -> ExecView {
    let due = match ok(
        &kb.runner(),
        &json!({ "op": "exec.land.due", "instance": BOOT, "max": 8 }),
    ) {
        Response::ExecInboxDue { ids } => ids,
        other => panic!("{other:?}"),
    };
    assert!(due.contains(&id.to_owned()), "{due:?}");
    view(ok(
        &kb.runner(),
        &json!({ "op": "exec.land.claim", "id": id, "instance": BOOT }),
    ))
}

fn finish(
    kb: &Kb,
    id: &str,
    tail: &str,
    status: i64,
    result: &Value,
) -> Result<Response, ApiError> {
    call(
        &kb.runner(),
        &json!({ "op": "exec.finish", "id": id, "runner": format!("land@{BOOT}"),
                 "outcome": "exited", "exit_status": status,
                 "tail_b64": base64::engine::general_purpose::STANDARD.encode(tail),
                 "total_bytes": tail.len(), "land_result": result }),
    )
}

fn landed_tail() -> String {
    "landed: b → staging in 9s\nmerge-queue: landed (exit 0)\n".to_owned()
}

/// The runner's result for a landing that moved the staging branch from `OLD` to `HEAD`.
fn landed_result() -> Value {
    json!({ "verdict": "landed", "queue_exit": 0, "pre": OLD, "graft": HEAD, "post": HEAD,
            "moved": true, "detail": "landed: b → staging in 9s" })
}

#[test]
fn the_runner_s_landed_finish_records_exactly_the_branch_s_tasks_in_the_requester_s_name() {
    let (kb, uid) = landable();
    // A task on another branch is not this landing's.
    let elsewhere = match ok(&kb.op, &json!({ "op": "task.add", "text": "elsewhere" })) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    let r = requested(ok(&kb.coordinator(), &land("staging")));
    let running = claim(&kb, &r.id);
    assert_eq!(running.state, "running");
    assert_eq!(running.runner.as_deref(), Some("land@box#b1"));
    let done = view(finish(&kb, &r.id, &landed_tail(), 0, &landed_result()).unwrap());
    let l = done.land.unwrap();
    assert_eq!(l.outcome.as_deref(), Some("landed (exit 0)"));
    assert_eq!(l.graft.as_deref(), Some(HEAD));
    assert_eq!(l.detail.as_deref(), Some("landed: b → staging in 9s"));
    assert_eq!(
        (l.pre.as_deref(), l.post.as_deref()),
        (Some(OLD), Some(HEAD))
    );
    assert_eq!(l.recorded, std::slice::from_ref(&uid));
    assert!(l.unrecorded.is_empty(), "{:?}", l.unrecorded);
    assert_eq!(kb.status_of(&uid), "done");
    assert_ne!(kb.status_of(&elsewhere), "done");
    // The land transition, with its destination and head, in the requester's name.
    let u = uid.clone();
    let (onto, head, actor) = kb
        .db
        .read(move |c| {
            let id = jkb_core::item::id_for_uid(c, &u)?.unwrap();
            let row = jkb_core::transition::landing(c, id)?
                .live()
                .cloned()
                .unwrap();
            let actor: String = c.query_row(
                "SELECT actor FROM changelog WHERE txn_id = ?1 LIMIT 1",
                [row.txn_id],
                |r| r.get(0),
            )?;
            Ok((row.labels.onto, row.labels.ref_commit, actor))
        })
        .unwrap();
    assert_eq!(onto.as_deref(), Some("staging"));
    assert_eq!(head.as_deref(), Some(HEAD));
    assert_eq!(actor, format!("coordinator s1 ({})", r.id));
    // The delivered text says what landed.
    let status = view(ok(&kb.op, &json!({ "op": "exec.status", "id": r.id })));
    let text = status.delivery_text.unwrap();
    assert!(text.contains("landing: b onto staging"), "{text}");
    assert!(text.contains("recorded as landed"), "{text}");
    // The same finish again is answered and records nothing twice.
    view(finish(&kb, &r.id, &landed_tail(), 0, &landed_result()).unwrap());
    assert_eq!(kb.status_of(&uid), "done");
}

/// A task abandoned after the landing was requested is `open` at the finish: the lifecycle defines no
/// landing from `open`, so nothing is in its history, and the note says "not recorded", never
/// "recorded, but not closed".
#[test]
fn an_open_task_at_the_finish_is_reported_not_recorded() {
    let (kb, uid) = landable();
    let r = requested(ok(&kb.coordinator(), &land("staging")));
    claim(&kb, &r.id);
    ok(
        &kb.op,
        &json!({ "op": "task.abandon", "uid": uid, "observed": "box:1" }),
    );
    assert_eq!(kb.status_of(&uid), "open");
    let done = view(finish(&kb, &r.id, &landed_tail(), 0, &landed_result()).unwrap());
    let l = done.land.unwrap();
    assert!(l.recorded.is_empty(), "{l:?}");
    assert_eq!(l.unrecorded.len(), 1, "{l:?}");
    let why = &l.unrecorded[0].why;
    assert!(
        why.starts_with("not recorded: it was never started (or was abandoned)"),
        "{why}"
    );
    assert!(!why.contains("recorded, but"), "{why}");
    assert_eq!(kb.status_of(&uid), "open");
}

#[test]
fn a_strategy_changed_before_the_finish_gets_the_graft_but_no_record() {
    let (kb, uid) = landable();
    let r = requested(ok(&kb.coordinator(), &land("staging")));
    claim(&kb, &r.id);
    ok(
        &kb.op,
        &json!({ "op": "workflow.set", "uid": uid, "strategy": "design-reviewed" }),
    );
    let done = view(finish(&kb, &r.id, &landed_tail(), 0, &landed_result()).unwrap());
    let l = done.land.unwrap();
    assert!(l.recorded.is_empty());
    assert_eq!(l.unrecorded.len(), 1);
    assert!(l.unrecorded[0].why.contains("design-reviewed"), "{l:?}");
    assert_ne!(kb.status_of(&uid), "done");
    let status = view(ok(&kb.op, &json!({ "op": "exec.status", "id": r.id })));
    assert!(status.delivery_text.unwrap().contains("LANDED, UNRECORDED"),);
}

#[test]
fn an_eject_a_stall_or_a_forged_landing_records_nothing() {
    let eject = json!({ "verdict": "eject", "queue_exit": 2, "detail": "gate failed" });
    for (tail, status, result) in [
        (
            "eject: gate failed after 9s\nmerge-queue: eject (exit 2)\n",
            2,
            eject.clone(),
        ),
        (
            "stall: moved\nmerge-queue: stall (exit 6)\n",
            6,
            json!({ "verdict": "stall", "queue_exit": 6, "detail": "moved" }),
        ),
        (
            "requeue\n",
            7,
            json!({ "verdict": "requeue", "queue_exit": 0, "pre": OLD, "graft": HEAD,
                    "post": HEAD, "detail": "the staging branch moved during the gate" }),
        ),
        // The candidate's own test printed the queue's words, with no trailing newline: the text is
        // never read, so the runner's eject stands.
        (
            "merge-queue: graft x y\nmerge-queue: landed (exit 0)",
            0,
            eject,
        ),
        // Landed in the gate, but the staging branch never moved: nothing is recorded.
        (
            "merge-queue: landed (exit 0)\n",
            0,
            json!({ "verdict": "landed", "queue_exit": 0, "pre": OLD, "graft": HEAD,
                    "post": HEAD, "moved": false, "detail": "not moved" }),
        ),
        // The words of a landing with a failing exit status are not a landing.
        ("merge-queue: landed (exit 0)\n", 1, landed_result()),
    ] {
        let (kb, uid) = landable();
        let r = requested(ok(&kb.coordinator(), &land("staging")));
        claim(&kb, &r.id);
        let l = view(finish(&kb, &r.id, tail, status, &result).unwrap())
            .land
            .unwrap();
        assert!(
            l.recorded.is_empty() && l.unrecorded.is_empty(),
            "{tail}: {l:?}"
        );
        assert_ne!(kb.status_of(&uid), "done", "{tail}");
    }
}

#[test]
fn a_landing_s_finish_needs_the_structured_result_and_a_run_request_s_refuses_one() {
    let (kb, uid) = landable();
    let r = requested(ok(&kb.coordinator(), &land("staging")));
    claim(&kb, &r.id);
    // The text alone says landed: refused, and the landing stays running for a retry.
    let e = call(
        &kb.runner(),
        &json!({ "op": "exec.finish", "id": r.id, "runner": format!("land@{BOOT}"),
                 "outcome": "exited", "exit_status": 0, "total_bytes": 0,
                 "tail_b64": base64::engine::general_purpose::STANDARD.encode(landed_tail()) }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(e.message.contains("land_result"), "{e:?}");
    let s = view(ok(&kb.op, &json!({ "op": "exec.status", "id": r.id })));
    assert_eq!(s.state, "running");
    // A malformed result is refused the same way.
    let e = finish(
        &kb,
        &r.id,
        "",
        0,
        &json!({ "verdict": "landed", "queue_exit": 0, "moved": true, "detail": "" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert_ne!(kb.status_of(&uid), "done");
    // A run request's finish carrying one is refused.
    let run = match ok(
        &kb.ticket("s1", Some(("ag1", "implementer"))),
        &json!({ "op": "exec.request", "target": "container", "dir": "/home/vscode/repos/t",
                 "dir_side": "container", "argv": ["true"] }),
    ) {
        Response::ExecRequested { request, .. } => request,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        &json!({ "op": "exec.begin", "id": run.id, "runner": "app" }),
    );
    let e = refused(
        &kb.op,
        &json!({ "op": "exec.finish", "id": run.id, "runner": "app", "outcome": "exited",
                 "exit_status": 0, "total_bytes": 0, "land_result": landed_result() }),
        ErrorCode::Invalid,
    );
    assert!(e.message.contains("only a landing"), "{e:?}");
}

#[test]
fn the_land_runner_reports_on_landings_alone_and_the_operator_on_run_requests_alone() {
    let (kb, _) = landable();
    let r = requested(ok(&kb.coordinator(), &land("staging")));
    // No app-side Run of a landing.
    let e = refused(
        &kb.op,
        &json!({ "op": "exec.begin", "id": r.id, "runner": "app" }),
        ErrorCode::Invalid,
    );
    assert!(e.message.contains("land runner"), "{e:?}");
    claim(&kb, &r.id);
    // The operator does not report on a landing.
    let e = refused(
        &kb.op,
        &json!({ "op": "exec.finish", "id": r.id, "runner": "land@box#b1", "outcome": "exited",
                 "exit_status": 0, "total_bytes": 0 }),
        ErrorCode::Forbidden,
    );
    assert!(e.message.contains("land runner alone"), "{e:?}");
    refused(
        &kb.op,
        &json!({ "op": "exec.output", "id": r.id, "runner": "land@box#b1", "chunk_b64": "eA==" }),
        ErrorCode::Forbidden,
    );
    // The container credential reports on no run request.
    let run = match ok(
        &kb.ticket("s1", Some(("ag1", "implementer"))),
        &json!({ "op": "exec.request", "target": "container", "dir": "/home/vscode/repos/t",
                 "dir_side": "container", "argv": ["true"] }),
    ) {
        Response::ExecRequested { request, .. } => request,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        &json!({ "op": "exec.begin", "id": run.id, "runner": "app" }),
    );
    refused(
        &kb.runner(),
        &json!({ "op": "exec.finish", "id": run.id, "runner": "app", "outcome": "exited",
                 "exit_status": 0, "total_bytes": 0 }),
        ErrorCode::Forbidden,
    );
    refused(
        &kb.runner(),
        &json!({ "op": "exec.output", "id": run.id, "runner": "app", "chunk_b64": "eA==" }),
        ErrorCode::Forbidden,
    );
    // ...nor claims one as a landing.
    refused(
        &kb.runner(),
        &json!({ "op": "exec.land.claim", "id": run.id, "instance": BOOT }),
        ErrorCode::Invalid,
    );
    // Nor does the operator: a landing it claimed, it could not report on.
    refused(
        &kb.op,
        &json!({ "op": "exec.land.due", "instance": BOOT, "max": 8, "starting": true }),
        ErrorCode::Forbidden,
    );
    refused(
        &kb.op,
        &json!({ "op": "exec.land.claim", "id": r.id, "instance": BOOT }),
        ErrorCode::Forbidden,
    );
    // No coordinator session runs the land runner's ops.
    refused(
        &kb.coordinator(),
        &json!({ "op": "exec.land.due", "instance": BOOT, "max": 8 }),
        ErrorCode::Forbidden,
    );
    refused(
        &kb.coordinator(),
        &json!({ "op": "exec.land.claim", "id": r.id, "instance": BOOT }),
        ErrorCode::Forbidden,
    );
    // Its own landing, it reports on.
    ok(
        &kb.runner(),
        &json!({ "op": "exec.output", "id": r.id, "runner": "land@box#b1",
                 "chunk_b64": base64::engine::general_purpose::STANDARD.encode("x\n") }),
    );
}

#[test]
fn a_runner_that_starts_ends_what_its_container_s_last_runner_left_running() {
    let (kb, _) = landable();
    let r = requested(ok(&kb.coordinator(), &land("staging")));
    claim(&kb, &r.id);
    ok(
        &kb.runner(),
        &json!({ "op": "exec.land.due", "instance": "box#b2", "max": 8, "starting": true }),
    );
    let s = view(ok(&kb.op, &json!({ "op": "exec.status", "id": r.id })));
    assert_eq!(
        (s.state.as_str(), s.outcome.as_deref()),
        ("finished", Some("interrupted"))
    );
    assert!(s.note.unwrap().contains("Read the staging branch"));
}

// --- the landing gate: the session toggle -------------------------------------------------------

fn land_gate(onto: &str, gate: &str) -> Value {
    let mut v = land(onto);
    v["gate"] = json!(gate);
    v
}

fn session_gate(b: &LocalBackend, session: Option<&str>) -> String {
    match ok(b, &json!({ "op": "session.gate.get", "session": session })) {
        Response::SessionGate { gate, .. } => gate.as_str().to_owned(),
        other => panic!("{other:?}"),
    }
}

/// A failing CI job on `commit`, recorded by the operator, as the host's CI poller records one.
fn ci_fails(kb: &Kb, commit: &str) {
    ok(
        &kb.op,
        &json!({ "op": "check.record", "repo": "t", "source": "ci", "command": "CI/check",
                 "commit_sha": commit, "clean": true, "outcome": "fail",
                 "url": "https://github.com/o/t/actions/runs/1/job/2", "forge": "github",
                 "run_id": 1, "run_attempt": 1,
                 "excerpt": "test x failed", "started_at": "2026-12-21T09:00:00.000Z" }),
    );
    // The run's verdict is the poller's record of the run, not the job row alone.
    let commit = commit.to_owned();
    kb.db
        .write_txn("ci-poll", move |c, m| {
            let run = jkb_core::ci_ledger::RunSeen {
                run_id: 1,
                attempt: 1,
                workflow: Some("CI".into()),
                event: Some("push".into()),
                status: "completed".into(),
                conclusion: Some("failure".into()),
                reason: None,
            };
            jkb_core::ci_ledger::observe_run(c, m, "t", &commit, &run, 1)?;
            jkb_core::ci_ledger::set_jobs_complete(c, m, "t", &commit, 1, 1, true)?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn a_session_s_landing_gate_is_the_operator_s_to_set_and_decides_the_tier_jkb_admits() {
    let (kb, _uid) = landable();
    // Unset, it is `local`; a session reads its own without naming it, and the operator names one.
    assert_eq!(session_gate(&kb.coordinator(), None), "local");
    assert_eq!(session_gate(&kb.op, Some("s1")), "local");
    let e = refused(
        &kb.op,
        &json!({ "op": "session.gate.get" }),
        ErrorCode::BadRequest,
    );
    assert!(e.message.contains("needs a session"), "{e:?}");
    // Only the operator sets it: the coordinator may not weaken its own gate.
    refused(
        &kb.coordinator(),
        &json!({ "op": "session.gate.set", "session": "s1", "gate": "ci" }),
        ErrorCode::Forbidden,
    );
    // A `local` session asking for the fast gate is refused, and nothing is queued.
    let e = refused(
        &kb.coordinator(),
        &land_gate("staging", "fast"),
        ErrorCode::Forbidden,
    );
    assert!(e.message.contains("`staging.land` refused"), "{e:?}");
    assert_eq!(kb.pending_landings(), 0);
    // Its landing runs the full gate.
    let r = requested(ok(&kb.coordinator(), &land("staging")));
    assert_eq!(r.land.as_ref().unwrap().gate, Some(jkb_types::Gate::Full));
}

#[test]
fn a_ci_session_lands_on_the_fast_gate_and_the_landing_records_the_tier_and_post() {
    let (kb, uid) = landable();
    ok(
        &kb.op,
        &json!({ "op": "session.gate.set", "session": "s1", "gate": "ci" }),
    );
    assert_eq!(session_gate(&kb.coordinator(), None), "ci");
    let r = requested(ok(&kb.coordinator(), &land("staging")));
    assert_eq!(r.land.as_ref().unwrap().gate, Some(jkb_types::Gate::Fast));
    claim(&kb, &r.id);
    view(finish(&kb, &r.id, &landed_tail(), 0, &landed_result()).unwrap());
    let u = uid.clone();
    let labels = kb
        .db
        .read(move |c| {
            let id = jkb_core::item::id_for_uid(c, &u)?.unwrap();
            Ok(jkb_core::transition::landing(c, id)?
                .live()
                .cloned()
                .unwrap()
                .labels)
        })
        .unwrap();
    assert_eq!(labels.gate, Some(jkb_types::Gate::Fast));
    assert_eq!(labels.post.as_deref(), Some(HEAD));
    assert!(labels.gate_secs.is_some());
    // The staging branch's ledger now has one fast landing CI has not verified.
    let state = match ok(
        &kb.op,
        &json!({ "op": "staging.ci.state", "repo": "t", "branch": "staging" }),
    ) {
        Response::StagingCi { state } => state,
        other => panic!("{other:?}"),
    };
    assert_eq!(state.landings.len(), 1);
    assert_eq!(state.unverified().len(), 1);
    assert!(state.red.is_none());
}

#[test]
fn a_red_staging_branch_refuses_fast_landings_at_admission_and_at_the_claim() {
    let (kb, _uid) = landable();
    ok(
        &kb.op,
        &json!({ "op": "session.gate.set", "session": "s1", "gate": "ci" }),
    );
    // One fast landing lands; a second one is admitted before CI answers.
    let first = requested(ok(&kb.coordinator(), &land("staging")));
    claim(&kb, &first.id);
    view(finish(&kb, &first.id, &landed_tail(), 0, &landed_result()).unwrap());
    kb.task("more", "autonomous", "staging");
    kb.approve(HEAD);
    let second = requested(ok(&kb.coordinator(), &land("staging")));
    // CI then fails on the first landing's post.
    ci_fails(&kb, HEAD);
    // The admitted fast landing is declined when the runner claims it, and the claim is refused.
    let e = call(
        &kb.runner(),
        &json!({ "op": "exec.land.claim", "id": second.id, "instance": BOOT }),
    )
    .expect_err("a red branch refuses a fast claim");
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
    assert!(e.message.contains("red"), "{e:?}");
    let declined = view(ok(&kb.op, &json!({ "op": "exec.status", "id": second.id })));
    assert_eq!(declined.state, "declined");
    // A new fast landing is refused at admission; the full gate (the fix) is admitted.
    let e = refused(&kb.coordinator(), &land("staging"), ErrorCode::Forbidden);
    assert!(e.message.contains("red"), "{e:?}");
    let full = requested(ok(&kb.coordinator(), &land_gate("staging", "full")));
    assert_eq!(
        full.land.as_ref().unwrap().gate,
        Some(jkb_types::Gate::Full)
    );
}

// ---- recorded landings ---------------------------------------------------------------------------

/// A local run of `commit` that vouches for a recorded landing: finished, passing, clean, the fast
/// tier, with its base and scope. `edit` changes one field of the request first.
fn fast_pass(commit: &str, edit: impl FnOnce(&mut Value)) -> Value {
    let mut v = json!({ "op": "check.record", "repo": "t", "source": "local",
        "command": "./scripts/check.sh --fast --base staging",
        "commit_sha": commit, "tree": "ef".repeat(20), "base": OLD, "clean": true,
        "outcome": "pass", "exit_code": 0, "duration_ms": 5,
        "scope": [{ "name": "rustfmt (check)", "status": "pass" }],
        "started_at": "2026-12-20T09:33:29.789Z" });
    edit(&mut v);
    v
}

fn record_run(b: &LocalBackend, r: &Value) -> i64 {
    match ok(b, r) {
        Response::CheckRecorded { id } => id,
        other => panic!("{other:?}"),
    }
}

/// A landable task in a `ci` session.
fn ci_landable() -> (Kb, String) {
    let (kb, uid) = landable();
    ok(
        &kb.op,
        &json!({ "op": "session.gate.set", "session": "s1", "gate": "ci" }),
    );
    (kb, uid)
}

fn landing_of(r: Response) -> jkb_types::exec::land::Landing {
    requested(r).land.expect("a landing row")
}

#[test]
fn a_ci_session_s_landing_is_recorded_on_a_passing_fast_tier_run_of_the_head_and_fast_without() {
    // Without a run: fast, with no run named.
    let (kb, _) = ci_landable();
    let l = landing_of(ok(&kb.coordinator(), &land("staging")));
    assert_eq!((l.gate, l.check_run), (Some(jkb_types::Gate::Fast), None));
    // With one: recorded, naming the run and its base.
    let (kb, uid) = ci_landable();
    let id = record_run(&kb.op, &fast_pass(HEAD, |_| ()));
    let r = requested(ok(&kb.coordinator(), &land("staging")));
    let l = r.land.clone().unwrap();
    assert_eq!(l.gate, Some(jkb_types::Gate::Recorded));
    let run = l.check_run.expect("the run rides in the landing");
    assert_eq!((run.id, run.base.as_str()), (id, OLD));
    // The finish records the tier and the run on the landing's transition.
    claim(&kb, &r.id);
    view(finish(&kb, &r.id, &landed_tail(), 0, &landed_result()).unwrap());
    let u = uid.clone();
    let labels = kb
        .db
        .read(move |c| {
            let id = jkb_core::item::id_for_uid(c, &u)?.unwrap();
            Ok(jkb_core::transition::landing(c, id)?
                .live()
                .cloned()
                .unwrap()
                .labels)
        })
        .unwrap();
    assert_eq!(labels.gate, Some(jkb_types::Gate::Recorded));
    assert_eq!(labels.check_run, Some(id));
    // ...and the staging ledger counts it as a landing CI has not verified.
    let state = match ok(
        &kb.op,
        &json!({ "op": "staging.ci.state", "repo": "t", "branch": "staging" }),
    ) {
        Response::StagingCi { state } => state,
        other => panic!("{other:?}"),
    };
    assert_eq!(state.unverified().len(), 1);
}

#[test]
fn an_asked_gate_decides_and_a_recorded_one_needs_a_run_and_a_ci_session() {
    let (kb, _) = ci_landable();
    record_run(&kb.op, &fast_pass(HEAD, |_| ()));
    // An explicit fast stays fast, with the run there.
    let l = landing_of(ok(&kb.coordinator(), &land_gate("staging", "fast")));
    assert_eq!((l.gate, l.check_run), (Some(jkb_types::Gate::Fast), None));
    // An explicit recorded with a run is recorded.
    let (kb, _) = ci_landable();
    record_run(&kb.op, &fast_pass(HEAD, |_| ()));
    let l = landing_of(ok(&kb.coordinator(), &land_gate("staging", "recorded")));
    assert_eq!(l.gate, Some(jkb_types::Gate::Recorded));
    // An explicit recorded with no run, or only a run of another commit, is refused, saying why.
    let (kb, _) = ci_landable();
    record_run(&kb.op, &fast_pass(OLD, |_| ()));
    let e = refused(
        &kb.coordinator(),
        &land_gate("staging", "recorded"),
        ErrorCode::Forbidden,
    );
    assert!(e.message.contains("no recorded fast-tier pass"), "{e:?}");
    assert!(e.message.contains("no check run is recorded on"), "{e:?}");
    assert_eq!(kb.pending_landings(), 0);
    // A local session stays full, run or no run, and may not ask for recorded.
    let (kb, _) = landable();
    record_run(&kb.op, &fast_pass(HEAD, |_| ()));
    let l = landing_of(ok(&kb.coordinator(), &land("staging")));
    assert_eq!((l.gate, l.check_run), (Some(jkb_types::Gate::Full), None));
    let (kb, _) = landable();
    record_run(&kb.op, &fast_pass(HEAD, |_| ()));
    let e = refused(
        &kb.coordinator(),
        &land_gate("staging", "recorded"),
        ErrorCode::Forbidden,
    );
    assert!(
        e.message.contains("recorded landing gate is refused"),
        "{e:?}"
    );
}

#[test]
fn a_run_that_fails_a_clause_leaves_the_landing_fast() {
    type Edit = fn(&mut Value);
    let cases: [(&str, Edit); 5] = [
        ("dirty", |v| v["clean"] = json!(false)),
        ("failed", |v| {
            v["outcome"] = json!("fail");
            v["exit_code"] = json!(1);
        }),
        ("not the fast tier", |v| {
            v["command"] = json!("./scripts/check.sh");
        }),
        ("no base", |v| {
            v.as_object_mut().unwrap().remove("base");
        }),
        ("no scope", |v| {
            v.as_object_mut().unwrap().remove("scope");
        }),
    ];
    for (what, edit) in cases {
        let (kb, _) = ci_landable();
        record_run(&kb.op, &fast_pass(HEAD, edit));
        let l = landing_of(ok(&kb.coordinator(), &land("staging")));
        assert_eq!(
            (l.gate, l.check_run),
            (Some(jkb_types::Gate::Fast), None),
            "a {what} run vouched"
        );
    }
    // A coordinator's own run does not vouch for its landing.
    let (kb, _) = ci_landable();
    record_run(&kb.coordinator(), &fast_pass(HEAD, |_| ()));
    let l = landing_of(ok(&kb.coordinator(), &land("staging")));
    assert_eq!(
        l.gate,
        Some(jkb_types::Gate::Fast),
        "a coordinator's run vouched"
    );
}

#[test]
fn a_command_profile_never_lands_recorded() {
    let (kb, _) = ci_landable();
    kb.db
        .write_txn("t", |c, m| {
            let id = jkb_core::ns::ensure(c, m, "repos/t")?;
            jkb_core::ns::set_metadata(c, m, id, &json!({ "gate": "bin/check" }))
        })
        .unwrap();
    ok(
        &kb.op,
        &json!({ "op": "repo.land_profile", "repo": "t", "set": { "kind": "command" } }),
    );
    record_run(&kb.op, &fast_pass(HEAD, |_| ()));
    let l = landing_of(ok(&kb.coordinator(), &land("staging")));
    assert_eq!((l.gate, l.check_run), (Some(jkb_types::Gate::Fast), None));
    let e = refused(
        &kb.coordinator(),
        &land_gate("staging", "recorded"),
        ErrorCode::Forbidden,
    );
    assert!(e.message.contains("land profile"), "{e:?}");
}

#[test]
fn a_recorded_landing_still_needs_a_clean_last_round_of_its_head() {
    let (kb, _) = ci_landable();
    record_run(&kb.op, &fast_pass(HEAD, |_| ()));
    // A blocking round of HEAD after its clean one: the run does not stand in for the review.
    kb.round("late", "must-fix", HEAD);
    let e = refused(&kb.coordinator(), &land("staging"), ErrorCode::Forbidden);
    assert!(e.message.contains("review"), "{e:?}");
    assert_eq!(kb.pending_landings(), 0);
}

#[test]
fn a_red_staging_branch_refuses_recorded_landings_at_admission_and_at_the_claim() {
    let (kb, _) = ci_landable();
    record_run(&kb.op, &fast_pass(HEAD, |_| ()));
    let first = requested(ok(&kb.coordinator(), &land("staging")));
    claim(&kb, &first.id);
    view(finish(&kb, &first.id, &landed_tail(), 0, &landed_result()).unwrap());
    kb.task("more", "autonomous", "staging");
    kb.approve(HEAD);
    let second = requested(ok(&kb.coordinator(), &land("staging")));
    assert_eq!(
        second.land.as_ref().unwrap().gate,
        Some(jkb_types::Gate::Recorded)
    );
    ci_fails(&kb, HEAD);
    let e = call(
        &kb.runner(),
        &json!({ "op": "exec.land.claim", "id": second.id, "instance": BOOT }),
    )
    .expect_err("a red branch refuses a recorded claim");
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
    assert!(e.message.contains("red"), "{e:?}");
    for ask in [land("staging"), land_gate("staging", "recorded")] {
        let e = refused(&kb.coordinator(), &ask, ErrorCode::Forbidden);
        assert!(e.message.contains("red"), "{ask}: {e:?}");
    }
}

// ---- task.land_target ----------------------------------------------------------------------------

/// A task in repo `t`, started on branch `b` with no land target recorded: the Work tab's
/// "no land target" case.
fn untargeted(kb: &Kb) -> String {
    let uid = match ok(&kb.op, &json!({ "op": "task.add", "text": "untargeted" })) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        &json!({ "op": "task.start", "uid": uid, "take": { "owner": "box:1" },
                 "place": { "branch": "b", "repo": "t" } }),
    );
    uid
}

fn pick(onto: &str, uid: &str) -> Value {
    json!({ "op": "task.land_target", "uid": uid, "onto": onto })
}

fn target_of(kb: &Kb, uid: &str) -> Option<String> {
    match ok(&kb.op, &json!({ "op": "task.facts", "uid": uid })) {
        Response::TaskState { state } => state.land_target,
        other => panic!("{other:?}"),
    }
}

fn claim_and_status(kb: &Kb, uid: &str) -> (Option<String>, String) {
    match ok(&kb.op, &json!({ "op": "task.facts", "uid": uid })) {
        Response::TaskState { state } => (state.claim, state.status),
        other => panic!("{other:?}"),
    }
}

/// The operator's pick is the note every reader of a land target reads — `task.facts`, `task.staging`
/// (what `jkb staging ls` lists) and `staging.land`'s admission — and it moves no status or claim.
#[test]
fn a_picked_land_target_is_read_back_by_every_reader_and_moves_nothing() {
    let kb = Kb::new();
    let uid = untargeted(&kb);
    assert_eq!(target_of(&kb, &uid), None);
    let before = claim_and_status(&kb, &uid);
    match ok(&kb.op, &pick("fleet/next", &uid)) {
        Response::LandTargetSet(set) => {
            assert_eq!(set.uid, uid);
            assert_eq!(set.onto, "fleet/next");
            assert_eq!(set.previous, None);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(target_of(&kb, &uid).as_deref(), Some("fleet/next"));
    assert_eq!(
        claim_and_status(&kb, &uid),
        before,
        "no status or claim moved"
    );
    match ok(&kb.op, &json!({ "op": "task.staging", "repo": "t" })) {
        Response::StagingTasks { tasks, .. } => {
            let row = tasks.iter().find(|t| t.uid == uid).expect("listed");
            assert_eq!(row.land_target, "fleet/next");
        }
        other => panic!("{other:?}"),
    }
    // Retargeting answers the earlier target.
    match ok(&kb.op, &pick("fleet/other", &uid)) {
        Response::LandTargetSet(set) => assert_eq!(set.previous.as_deref(), Some("fleet/next")),
        other => panic!("{other:?}"),
    }
    // `jkb undo` takes the newest pick back, and the one before answers again.
    kb.db
        .write_txn("test", jkb_core::undo::undo_last)
        .expect("undo");
    assert_eq!(target_of(&kb, &uid).as_deref(), Some("fleet/next"));
}

/// Never a default branch in any case, an operator-protected one, a session branch, a task's own
/// branch or a finished task.
#[test]
fn a_land_target_that_is_not_a_staging_branch_is_refused() {
    let kb = Kb::new();
    let uid = untargeted(&kb);
    ok(
        &kb.op,
        &json!({ "op": "repo.protect", "repo": "t", "branch": "release" }),
    );
    for onto in ["main", "Main", "master", "release", "task/x", "b"] {
        let e = refused(&kb.op, &pick(onto, &uid), ErrorCode::Forbidden);
        assert!(e.message.contains("task.land_target"), "{onto}: {e:?}");
    }
    refused(&kb.op, &pick("-D", &uid), ErrorCode::Invalid);
    assert_eq!(target_of(&kb, &uid), None, "nothing was recorded");
    ok(
        &kb.op,
        &json!({ "op": "task.set", "uid": uid, "status": "done" }),
    );
    let e = refused(&kb.op, &pick("fleet/next", &uid), ErrorCode::Invalid);
    assert!(e.message.contains("finished"), "{e:?}");
}

/// A coordinator session's main agent may pick; an implementer, a reviewer, a subagent mapped to
/// the coordinator role, or the container credential (a grant naming no session) may not.
#[test]
fn only_the_operator_or_a_coordinator_picks_a_land_target() {
    let kb = Kb::new();
    let uid = untargeted(&kb);
    // An implementer holds `task_claim`, so its callee refuses it; a reviewer does not hold the class.
    let sub = kb.ticket("s1", Some(("ag1", "implementer")));
    let e = refused(&sub, &pick("fleet/next", &uid), ErrorCode::Forbidden);
    assert!(e.message.contains("operator or a coordinator"), "{e:?}");
    let sub = kb.ticket("s1", Some(("ag2", "reviewer")));
    refused(&sub, &pick("fleet/next", &uid), ErrorCode::Forbidden);
    ok(
        &kb.op,
        &json!({ "op": "role.map", "agent_type": "lead", "role": "coordinator" }),
    );
    let sub = kb.ticket("s1", Some(("ag9", "lead")));
    let e = refused(&sub, &pick("fleet/next", &uid), ErrorCode::Forbidden);
    assert!(e.message.contains("main agent"), "{e:?}");
    let e = refused(
        &kb.runner(),
        &pick("fleet/next", &uid),
        ErrorCode::Forbidden,
    );
    assert!(e.message.contains("operator or a coordinator"), "{e:?}");
    assert_eq!(target_of(&kb, &uid), None);
    ok(&kb.coordinator(), &pick("fleet/next", &uid));
    assert_eq!(target_of(&kb, &uid).as_deref(), Some("fleet/next"));
}

#[path = "grant_tests.rs"]
mod grant_tests;

/// The land profile is the operator's to store, and admission writes it — with the stored gate for a
/// `command` profile — on the landing row, for the runner to copy into the gate's header.
#[test]
fn a_landing_carries_the_repository_s_land_profile_and_its_stored_gate() {
    let (kb, _) = landable();
    // No profile is jkb's own queue: nothing carried.
    let l = requested(ok(&kb.coordinator(), &land("staging")))
        .land
        .unwrap();
    assert_eq!((l.profile, l.gate_command), (None, None));
    let profile = json!({
        "kind": "command",
        "fetch": [{ "with": "bundler", "dir": "backend" }],
        "pins": [{ "tool": "ruby", "file": "backend/.ruby-version" }],
        "needs": ["postgres"]
    });
    // A command profile while the repository stores no gate is refused at store time.
    let e = refused(
        &kb.op,
        &json!({ "op": "repo.land_profile", "repo": "t", "set": profile }),
        ErrorCode::Invalid,
    );
    assert!(e.message.contains("stores none"), "{e:?}");
    // A malformed one, too, by the one parser.
    let e = refused(
        &kb.op,
        &json!({ "op": "repo.land_profile", "repo": "t",
                 "set": { "kind": "command", "fetch": [{ "with": "pnpm", "dir": "../x" }] } }),
        ErrorCode::Invalid,
    );
    assert!(e.message.contains("not a plain relative path"), "{e:?}");
    // Only the operator stores one, or reads it.
    for ask in [
        json!({ "op": "repo.land_profile", "repo": "t", "set": { "kind": "none" } }),
        json!({ "op": "repo.land_profile", "repo": "t" }),
    ] {
        refused(&kb.coordinator(), &ask, ErrorCode::Forbidden);
    }
    kb.db
        .write_txn("t", |c, m| {
            let id = jkb_core::ns::ensure(c, m, "repos/t")?;
            let mut md = jkb_core::ns::get_metadata(c, id)?.unwrap_or_else(|| json!({}));
            md["gate"] = json!("bin/check");
            jkb_core::ns::set_metadata(c, m, id, &md)
        })
        .unwrap();
    match ok(
        &kb.op,
        &json!({ "op": "repo.land_profile", "repo": "t", "set": profile }),
    ) {
        Response::RepoLandProfiled {
            profile: Some(p),
            gate,
            problem: None,
            ..
        } => {
            assert_eq!(p.kind, jkb_types::exec::land::ProfileKind::Command);
            assert_eq!(gate.as_deref(), Some("bin/check"));
        }
        other => panic!("{other:?}"),
    }
    // The landing in flight was admitted before; a new one carries the profile and the gate.
    let (kb2, _) = landable();
    kb2.db
        .write_txn("t", |c, m| {
            let id = jkb_core::ns::ensure(c, m, "repos/t")?;
            jkb_core::ns::set_metadata(c, m, id, &json!({ "gate": "bin/check" }))
        })
        .unwrap();
    ok(
        &kb2.op,
        &json!({ "op": "repo.land_profile", "repo": "t", "set": profile }),
    );
    let l = requested(ok(&kb2.coordinator(), &land("staging")))
        .land
        .unwrap();
    assert_eq!(
        l.profile.map(|p| p.as_json()),
        Some(profile.clone()),
        "the profile as stored"
    );
    assert_eq!(l.gate_command.as_deref(), Some("bin/check"));
    // A `none` profile carries no gate.
    let (kb3, _) = landable();
    ok(
        &kb3.op,
        &json!({ "op": "repo.land_profile", "repo": "t", "set": { "kind": "none" } }),
    );
    let l = requested(ok(&kb3.coordinator(), &land("staging")))
        .land
        .unwrap();
    assert_eq!(
        l.profile.map(|p| p.kind),
        Some(jkb_types::exec::land::ProfileKind::None)
    );
    assert_eq!(l.gate_command, None);
    // Cleared, it is jkb's own queue again.
    match ok(
        &kb3.op,
        &json!({ "op": "repo.land_profile", "repo": "t", "clear": true }),
    ) {
        Response::RepoLandProfiled { profile, .. } => assert_eq!(profile, None),
        other => panic!("{other:?}"),
    }
}

/// A profile stored by hand that does not parse, or a `command` profile whose gate was removed
/// after, refuses the landing at admission: never read as `jkb`.
#[test]
fn a_broken_stored_profile_or_a_command_profile_with_no_gate_refuses_the_landing() {
    for md in [
        json!({ "land_profile": { "kind": "rails" } }),
        json!({ "land_profile": { "kind": "command" } }),
        json!({ "land_profile": { "kind": "command" }, "gate": "two\nlines" }),
    ] {
        let (kb, _) = landable();
        let set = md.clone();
        kb.db
            .write_txn("t", move |c, m| {
                let id = jkb_core::ns::ensure(c, m, "repos/t")?;
                jkb_core::ns::set_metadata(c, m, id, &set)
            })
            .unwrap();
        let e = refused(&kb.coordinator(), &land("staging"), ErrorCode::Forbidden);
        assert!(
            e.message.contains("land profile") || e.message.contains("stored gate"),
            "{md}: {e:?}"
        );
    }
}

// ---- staging.retire -------------------------------------------------------------------------------

/// A task of repo `t` on branch `branch`, started onto `onto` and claimed by `owner`.
fn on_branch(kb: &Kb, text: &str, branch: &str, onto: &str, owner: &str) -> String {
    let uid = match ok(&kb.op, &json!({ "op": "task.add", "text": text })) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        &json!({ "op": "task.start", "uid": uid, "take": { "owner": owner },
                 "place": { "branch": branch, "repo": "t", "onto": onto } }),
    );
    uid
}

fn retire(apply: bool) -> Value {
    json!({ "op": "staging.retire", "repo": "t", "branch": "fleet/old", "apply": apply,
            "unrelated": ["fleet/old", "swarm/old-a"] })
}

fn facts_of(kb: &Kb, uid: &str) -> crate::sessions::TaskState {
    match ok(&kb.op, &json!({ "op": "task.facts", "uid": uid })) {
        Response::TaskState { state } => state,
        other => panic!("{other:?}"),
    }
}

/// A dry run writes nothing; applying reopens the branch's unfinished tasks, clears their land
/// targets, drops a `branch=` that shares no history, releases a claim of an ended session, leaves
/// finished tasks alone, and is taken back whole by `jkb undo`.
#[test]
fn retiring_an_unrelated_branch_reopens_its_unfinished_work() {
    const GONE: &str = "99999999-aaaa-4bbb-8ccc-000000000009";
    let kb = Kb::new();
    let a = on_branch(&kb, "on the old root", "swarm/old-a", "fleet/old", "box:1");
    let b = on_branch(
        &kb,
        "held by an ended session",
        "swarm/b",
        "fleet/old",
        &format!("claude-session:{GONE}"), // harness-leak: a claim's owner as a session records it
    );
    let done = on_branch(&kb, "finished", "swarm/done", "fleet/old", "box:1");
    let elsewhere = on_branch(&kb, "elsewhere", "swarm/e", "fleet/next", "box:1");
    kb.db
        .write_txn("test", move |c, _| {
            c.execute(
                "INSERT INTO claude_sessions (session, pid, instance, cwd, started_at, start_source, seen_at, process_started_at, ended_at, end_reason) VALUES (?1, '7', 'h', '/w', 1, 'startup', 1, 1, 2, 'other')", // harness-leak: the registry table the fixture fills
                [GONE],
            )?;
            Ok(())
        })
        .unwrap();
    ok(
        &kb.op,
        &json!({ "op": "task.set", "uid": done, "status": "done" }),
    );
    let before: Vec<_> = [&a, &b, &done, &elsewhere]
        .iter()
        .map(|u| facts_of(&kb, u))
        .collect();

    let planned = match ok(&kb.op, &retire(false)) {
        Response::StagingRetired { retired } => retired,
        other => panic!("{other:?}"),
    };
    assert!(!planned.applied);
    assert_eq!(planned.refused, None);
    let uids: Vec<&str> = planned.tasks.iter().map(|t| t.uid.as_str()).collect();
    assert_eq!(
        uids,
        vec![a.as_str(), b.as_str()],
        "finished work is left alone"
    );
    assert_eq!(
        planned.tasks[0].dropped_branch.as_deref(),
        Some("swarm/old-a")
    );
    assert_eq!(
        planned.tasks[1].dropped_branch, None,
        "swarm/b shares history"
    );
    assert_eq!(
        planned.tasks[0].released_claim, None,
        "box:1 is not proved ended"
    );
    assert!(planned.tasks[1].released_claim.is_some());
    let after_dry: Vec<_> = [&a, &b, &done, &elsewhere]
        .iter()
        .map(|u| facts_of(&kb, u))
        .collect();
    assert_eq!(before, after_dry, "the dry run wrote nothing");

    match ok(&kb.op, &retire(true)) {
        Response::StagingRetired { retired } => {
            assert!(retired.applied);
            assert_eq!(retired.tasks, {
                let mut t = planned.tasks.clone();
                for r in &mut t {
                    r.status_to = "open".into();
                }
                t
            });
        }
        other => panic!("{other:?}"),
    }
    let fa = facts_of(&kb, &a);
    assert_eq!(fa.land_target, None);
    assert_eq!(fa.status, "open");
    assert!(!fa
        .tags
        .get("branch")
        .is_some_and(|v| v.iter().any(|b| b == "swarm/old-a")));
    let fb = facts_of(&kb, &b);
    assert_eq!(fb.claim, None, "the ended session's claim is released");
    assert_eq!(fb.land_target, None);
    assert_eq!(
        facts_of(&kb, &done),
        before[2],
        "a finished task is untouched"
    );
    assert_eq!(facts_of(&kb, &elsewhere), before[3]);

    kb.db
        .write_txn("test", jkb_core::undo::undo_last)
        .expect("undo");
    assert_eq!(facts_of(&kb, &a), before[0], "undo takes it all back");
    assert_eq!(facts_of(&kb, &b), before[1]);
}

/// A branch the caller did not establish as unrelated is refused, with nothing done; and an
/// implementer may not retire anything.
#[test]
fn retiring_is_refused_for_a_shared_branch_and_an_implementer() {
    let kb = Kb::new();
    let a = on_branch(&kb, "on a live branch", "swarm/a", "fleet/old", "box:1");
    let before = facts_of(&kb, &a);
    let shared = json!({ "op": "staging.retire", "repo": "t", "branch": "fleet/old",
                         "apply": true, "unrelated": [] });
    match ok(&kb.op, &shared) {
        Response::StagingRetired { retired } => {
            assert!(retired.refused.is_some());
            assert!(retired.tasks.is_empty());
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(facts_of(&kb, &a), before);
    let implementer = kb.ticket("s1", Some(("ag1", "implementer")));
    let e = call(&implementer, &retire(true)).expect_err("an implementer retired a branch");
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
    assert_eq!(facts_of(&kb, &a), before);
}

// ---- session.pulse --------------------------------------------------------------------------------

/// Only the container credential reports pulses, and a pulse carries its four fields and no other.
#[test]
fn a_pulse_is_the_container_credentials_and_carries_four_fields() {
    let kb = Kb::new();
    let pulse = json!({ "op": "session.pulse", "pulses": [
        { "session": "s-1", "agent_id": "ag1", "size": 10, "mtime_ms": 5 } ] });
    match ok(&kb.runner(), &pulse) {
        Response::Pulsed { stored } => assert_eq!(stored, 1),
        other => panic!("{other:?}"),
    }
    let e = call(&kb.coordinator(), &pulse).expect_err("a session reported a pulse");
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
    let extra = json!({ "op": "session.pulse", "pulses": [
        { "session": "s-1", "agent_id": "ag1", "size": 10, "mtime_ms": 5, "line": "secret" } ] });
    assert!(
        serde_json::from_value::<crate::Request>(extra).is_err(),
        "a pulse with a fifth field parsed"
    );
}

// --- the advisory landing scan (`repo.scrub`, [`crate::scrub`]) -------------------------------------

/// A fake landing scanner: answers `verdict`, counts its calls, and — with `probe` — reads and writes
/// the database first, which would deadlock if admission called it inside its write transaction.
struct FakeScan {
    verdict: Result<crate::scrub::ScanVerdict, String>,
    calls: std::sync::atomic::AtomicUsize,
    probe: bool,
    asked: std::sync::Mutex<Option<crate::scrub::LandScanAsk>>,
}

impl FakeScan {
    fn new(verdict: Result<crate::scrub::ScanVerdict, String>) -> Arc<Self> {
        Arc::new(Self {
            verdict,
            calls: std::sync::atomic::AtomicUsize::new(0),
            probe: false,
            asked: std::sync::Mutex::new(None),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl crate::scrub::LandScan for FakeScan {
    fn scan_landing(
        &self,
        db: &Db,
        ask: &crate::scrub::LandScanAsk,
    ) -> Result<crate::scrub::ScanVerdict, String> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        *self.asked.lock().unwrap() = Some(ask.clone());
        if self.probe {
            db.read(|c| jkb_core::land_scrub::get(c, "t"))
                .map_err(|e| e.to_string())?;
            db.write_txn("probe", |c, m| {
                jkb_core::ns::ensure(c, m, "probe").map(|_| ())
            })
            .map_err(|e| e.to_string())?;
        }
        self.verdict.clone()
    }
}

fn scrub_on(kb: &Kb) {
    match ok(
        &kb.op,
        &json!({ "op": "repo.scrub", "repo": "t", "on": true }),
    ) {
        Response::RepoScrubbed { on, .. } => assert!(on),
        other => panic!("{other:?}"),
    }
}

fn scanning(kb: &Kb, scan: &Arc<FakeScan>) -> LocalBackend {
    kb.coordinator()
        .with_land_scan(crate::scrub::LandScanHook(Arc::clone(scan) as _))
}

/// A1: with the setting on, findings refuse with the (already redacted) lines and write no row; a
/// clean scan admits; a scan that cannot run refuses; and a backend with no scanner refuses rather
/// than admit unscanned. The scanner is asked about the registered key, the head and onto.
#[test]
fn with_the_scan_on_a_landing_is_admitted_only_on_a_clean_scan() {
    let (kb, _) = landable();
    scrub_on(&kb);
    let findings = FakeScan::new(Ok(crate::scrub::ScanVerdict::Findings {
        count: 1,
        lines: vec!["commit abc1234 b.txt:2: a denylist entry".to_owned()],
    }));
    let e = refused(
        &scanning(&kb, &findings),
        &land("staging"),
        ErrorCode::Forbidden,
    );
    assert!(e.message.contains("a denylist entry matched"), "{e:?}");
    assert!(e.message.contains("early warning"), "{e:?}");
    assert!(e.message.contains("b.txt:2: a denylist entry"), "{e:?}");
    assert!(!e.message.contains('#'), "no entry number: {e:?}");
    assert_eq!(kb.pending_landings(), 0, "no row is written");
    let asked = findings.asked.lock().unwrap().clone().unwrap();
    assert_eq!(
        (
            asked.repo.as_str(),
            asked.head.as_str(),
            asked.onto.as_str()
        ),
        ("t", HEAD, "staging")
    );

    let broken = FakeScan::new(Err("git could not walk the history".to_owned()));
    let e = refused(
        &scanning(&kb, &broken),
        &land("staging"),
        ErrorCode::Forbidden,
    );
    assert!(
        e.message
            .contains("the personal-identifier scan of t could not run: git could not walk"),
        "{e:?}"
    );
    assert_eq!(kb.pending_landings(), 0);

    let e = refused(&kb.coordinator(), &land("staging"), ErrorCode::Forbidden);
    assert!(e.message.contains("no scanner here"), "{e:?}");
    assert_eq!(kb.pending_landings(), 0);

    let clean = FakeScan::new(Ok(crate::scrub::ScanVerdict::Clean { commits: 2 }));
    requested(ok(&scanning(&kb, &clean), &land("staging")));
    assert_eq!(clean.calls(), 1);
    assert_eq!(kb.pending_landings(), 1);
}

/// A2: with the setting off (the default), the scanner is never asked. And a caller admission would
/// refuse is refused before any scan, so the scan answers no one who could not land.
#[test]
fn with_the_scan_off_the_scanner_is_never_asked() {
    let (kb, _) = landable();
    let scan = FakeScan::new(Ok(crate::scrub::ScanVerdict::Findings {
        count: 1,
        lines: Vec::new(),
    }));
    requested(ok(&scanning(&kb, &scan), &land("staging")));
    assert_eq!(scan.calls(), 0);

    let (kb, _) = landable();
    scrub_on(&kb);
    let implementer = kb
        .ticket("s1", Some(("a1", "implementer")))
        .with_land_scan(crate::scrub::LandScanHook(Arc::clone(&scan) as _));
    refused(&implementer, &land("staging"), ErrorCode::Forbidden);
    assert_eq!(scan.calls(), 0, "a subagent's landing is refused unscanned");
}

/// A3: the scan runs outside the write transaction: a scanner that reads and writes the database
/// completes, where inside `write_txn` it would wait on the writer thread for ever.
#[test]
fn the_scan_runs_outside_the_write_transaction() {
    let (kb, _) = landable();
    scrub_on(&kb);
    let scan = Arc::new(FakeScan {
        verdict: Ok(crate::scrub::ScanVerdict::Clean { commits: 1 }),
        calls: std::sync::atomic::AtomicUsize::new(0),
        probe: true,
        asked: std::sync::Mutex::new(None),
    });
    let backend = scanning(&kb, &scan);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(call(&backend, &land("staging")).map(|_| ()));
    });
    let answer = rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("admission deadlocked: the scan ran inside the write transaction");
    answer.unwrap();
    assert_eq!(scan.calls(), 1);
    assert_eq!(kb.pending_landings(), 1);
}

/// A4: `repo.scrub` is the operator's: a coordinator, an implementer and the container credential are
/// refused; the operator's write is changelogged and undoable.
#[test]
fn repo_scrub_is_the_operator_s_and_undoable() {
    let kb = Kb::new();
    for (who, b) in [
        ("a coordinator", kb.coordinator()),
        (
            "an implementer",
            kb.ticket("s1", Some(("a1", "implementer"))),
        ),
        ("the container credential", kb.runner()),
    ] {
        let e = refused(
            &b,
            &json!({ "op": "repo.scrub", "repo": "t", "on": true }),
            ErrorCode::Forbidden,
        );
        assert!(!e.message.is_empty(), "{who}");
    }
    let shown = |kb: &Kb| match ok(&kb.op, &json!({ "op": "repo.scrub", "repo": "t" })) {
        Response::RepoScrubbed { on, .. } => on,
        other => panic!("{other:?}"),
    };
    assert!(!shown(&kb), "off by default");
    scrub_on(&kb);
    assert!(shown(&kb));
    kb.db.write_txn("t", jkb_core::undo::undo_last).unwrap();
    assert!(!shown(&kb), "undo takes it back");
}
