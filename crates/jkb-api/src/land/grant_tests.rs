//! A session's strategy, end to end through the ops: a live, scoped grant read at each act
//! (`jkb_core::workflow::store::current_for`), for the session's main agent alone.

use serde_json::json;

use super::{call, claim, finish, land, landed_result, landed_tail, ok, refused, requested, view};
use super::{Kb, HEAD};
use crate::{ErrorCode, LocalBackend, Response};

/// A Design section carrying the decision brief: each of jkb's brief labels in order, then the build
/// detail.
fn briefed() -> String {
    use jkb_core::workflow::approvals::{BRIEF, BUILD};
    let mut text = String::from("Design: Approve: read it once.\n");
    for label in BRIEF {
        text.push_str(label);
        text.push_str("\nWhat the part says.\n");
    }
    text.push_str(BUILD);
    text.push_str("\nThe files.\n");
    text
}

/// The operator's definition the session grants here: the coordinator approves designs and lands.
const WIDE: &str = "agent-designs-agent-lands";

impl Kb {
    /// [`WIDE`] defined, and set on session `s1` for the repositories `repos`.
    fn grant_s1(&self, repos: &[&str]) {
        crate::test_repo::mount(&self.db);
        ok(
            &self.op,
            &json!({ "op": "workflow.define", "name": WIDE, "describe": "The coordinator lands.",
                     "spec": { "graph": "design-gate",
                               "toggles": { "approves_design": ["operator", "coordinator"],
                                            "lands": ["operator", "coordinator"] } } }),
        );
        ok(
            &self.op,
            &json!({ "op": "session.strategy", "session": "s1", "strategy": WIDE,
                     "repos": repos }),
        );
    }

    /// A task of repository `t` nobody pinned, its design submitted declaring `decisions`
    /// (`None`: declaring nothing), started on branch `b` onto `staging` and claimed by `owner`.
    fn designed(&self, text: &str, decisions: Option<&[&str]>, owner: &str) -> String {
        let uid = match ok(&self.op, &json!({ "op": "task.add", "text": text })) {
            Response::Added { added } => added.uid,
            other => panic!("{other:?}"),
        };
        // A design that declares an operator decision opens with the decision brief.
        ok(
            &self.op,
            &json!({ "op": "task.edit", "uid": uid, "text": briefed(), "append": true }),
        );
        let mut submit = json!({ "op": "workflow.fire", "uid": uid, "event": "submit_design" });
        if let Some(d) = decisions {
            submit["decisions"] = json!(d);
        }
        ok(&self.op, &submit);
        ok(
            &self.op,
            &json!({ "op": "task.start", "uid": uid, "take": { "owner": owner },
                     "place": { "branch": "b", "repo": "t", "onto": "staging" } }),
        );
        uid
    }

    fn fire(b: &LocalBackend, uid: &str, event: &str) -> crate::rbac::WorkflowMove {
        match ok(
            b,
            &json!({ "op": "workflow.fire", "uid": uid, "event": event }),
        ) {
            Response::WorkflowMoved { outcome } => outcome,
            other => panic!("{other:?}"),
        }
    }

    /// The operator approves `uid`'s design.
    fn operator_approves(&self, uid: &str) {
        assert!(Self::fire(&self.op, uid, "approve_design").moved);
    }

    /// The `via` of `uid`'s newest workflow row of `event`.
    fn via_of(&self, uid: &str, event: &str) -> Option<jkb_types::grant::Via> {
        let (u, e) = (uid.to_owned(), event.to_owned());
        self.db
            .read(move |c| {
                let id = jkb_core::item::id_for_uid(c, &u)?.unwrap();
                Ok(jkb_core::workflow::store::history(c, id)?
                    .into_iter()
                    .rev()
                    .find(|r| r.event == e)
                    .and_then(|r| r.via))
            })
            .unwrap()
    }
}

/// S1's main agent approves and lands an unpinned task of its scope under its session's strategy;
/// the approval's row, the approvals feed, the landing record and the `landed` row each name the
/// grant.
#[test]
fn a_session_s_grant_lets_its_coordinator_approve_and_land_and_every_act_names_it() {
    let kb = Kb::new();
    kb.grant_s1(&["t"]);
    let uid = kb.designed("work", Some(&["none"]), "claude-session:s1");
    let moved = Kb::fire(&kb.coordinator(), &uid, "approve_design");
    assert!(moved.moved, "{moved:?}");
    let via = kb
        .via_of(&uid, "approve_design")
        .expect("the approval names the grant");
    assert_eq!(
        (via.session.as_str(), via.source.as_str()),
        ("s1", "agent-designs-agent-lands@1")
    );
    assert_eq!(via.repos, ["t"]);
    match ok(&kb.op, &json!({ "op": "workflow.approvals" })) {
        Response::Approvals { approvals } => {
            assert_eq!(approvals.len(), 1);
            assert_eq!(approvals[0].via.as_ref(), Some(&via));
        }
        other => panic!("{other:?}"),
    }
    kb.approve(HEAD);
    let r = requested(ok(&kb.coordinator(), &land("staging")));
    let l = r.land.clone().unwrap();
    assert_eq!(
        l.tasks[0].strategy, "default:design-reviewed",
        "the task's own strategy"
    );
    assert_eq!(l.tasks[0].via.as_ref(), Some(&via));
    claim(&kb, &r.id);
    let done = view(finish(&kb, &r.id, &landed_tail(), 0, &landed_result()).unwrap());
    assert_eq!(done.land.unwrap().recorded, std::slice::from_ref(&uid));
    assert_eq!(kb.via_of(&uid, "observed_landed").as_ref(), Some(&via));
}

/// With no grant on the session, its coordinator is refused the approval and the landing, as today.
#[test]
fn without_a_grant_the_coordinator_neither_approves_nor_lands() {
    let kb = Kb::new();
    let uid = kb.designed("work", Some(&["none"]), "claude-session:s1");
    let moved = Kb::fire(&kb.coordinator(), &uid, "approve_design");
    assert!(!moved.moved, "{moved:?}");
    kb.operator_approves(&uid);
    kb.approve(HEAD);
    let e = refused(&kb.coordinator(), &land("staging"), ErrorCode::Forbidden);
    assert!(e.message.contains("design-reviewed"), "{e:?}");
}

/// A task the operator pinned by hand runs its pin: the grant widens neither its approval nor its
/// landing.
#[test]
fn a_hand_pinned_task_gets_no_grant() {
    let kb = Kb::new();
    kb.grant_s1(&["t"]);
    let uid = kb.designed("work", Some(&["none"]), "claude-session:s1");
    ok(
        &kb.op,
        &json!({ "op": "workflow.set", "uid": uid, "strategy": "design-reviewed" }),
    );
    let moved = Kb::fire(&kb.coordinator(), &uid, "approve_design");
    assert!(!moved.moved);
    assert!(moved
        .refusal
        .unwrap()
        .contains("pinned its strategy by hand"));
    kb.operator_approves(&uid);
    kb.approve(HEAD);
    let e = refused(&kb.coordinator(), &land("staging"), ErrorCode::Forbidden);
    assert!(e.message.contains("by hand"), "{e:?}");
}

/// A design that declared an operator decision is approved by the operator alone, under the grant
/// too; once the operator approved it, the session's grant lands it (the operator's change to the
/// design: only the design approval stays with the operator).
#[test]
fn an_operator_decision_keeps_the_approval_with_the_operator_and_the_grant_lands_it() {
    let kb = Kb::new();
    kb.grant_s1(&["t"]);
    let uid = kb.designed("work", Some(&["security"]), "claude-session:s1");
    let moved = Kb::fire(&kb.coordinator(), &uid, "approve_design");
    assert!(!moved.moved, "{moved:?}");
    assert!(moved.refusal.unwrap().contains("operator decision"));
    kb.approve(HEAD);
    let e = refused(&kb.coordinator(), &land("staging"), ErrorCode::Forbidden);
    assert!(e.message.contains("operator decision"), "{e:?}");
    kb.operator_approves(&uid);
    assert_eq!(
        kb.via_of(&uid, "approve_design"),
        None,
        "the operator's own"
    );
    let r = requested(ok(&kb.coordinator(), &land("staging")));
    assert!(r.land.unwrap().tasks[0].via.is_some());
}

/// The grant follows the claim, never the task: while another session holds it, S1's coordinator
/// gets no grant.
#[test]
fn a_task_another_session_holds_gets_no_grant() {
    let kb = Kb::new();
    kb.grant_s1(&["t"]);
    let uid = kb.designed("work", Some(&["none"]), "claude-session:s2");
    let moved = Kb::fire(&kb.coordinator(), &uid, "approve_design");
    assert!(!moved.moved);
    assert!(moved.refusal.unwrap().contains("another session holds"));
    kb.operator_approves(&uid);
    kb.approve(HEAD);
    let e = refused(&kb.coordinator(), &land("staging"), ErrorCode::Forbidden);
    assert!(e.message.contains("another session holds"), "{e:?}");
}

/// The scope: a grant for another repository admits nothing here, and says so naming its scope; a
/// landing made in a repository outside the scope is refused even for a task in scope.
#[test]
fn a_task_or_a_landing_outside_the_scope_is_refused_naming_the_scope() {
    let kb = Kb::new();
    crate::test_repo::know(&kb.db, &["jkb"]);
    kb.grant_s1(&["jkb"]);
    let uid = kb.designed("work", Some(&["none"]), "claude-session:s1");
    let moved = Kb::fire(&kb.coordinator(), &uid, "approve_design");
    assert!(!moved.moved);
    let why = moved.refusal.unwrap();
    assert!(why.contains("scope: jkb"), "{why}");
    kb.operator_approves(&uid);
    kb.approve(HEAD);
    let e = refused(&kb.coordinator(), &land("staging"), ErrorCode::Forbidden);
    assert!(e.message.contains("scope: jkb"), "{e:?}");

    // In scope by its own repository, but landed into another.
    let kb = Kb::new();
    kb.grant_s1(&["t"]);
    let uid = kb.designed("work", Some(&["none"]), "claude-session:s1");
    ok(
        &kb.op,
        &json!({ "op": "task.tag", "uid": uid, "facet_value": "repo=other", "mode": "add" }),
    );
    kb.approve(HEAD);
    let mut elsewhere = land("staging");
    elsewhere["repo"] = json!("other");
    let e = refused(&kb.coordinator(), &elsewhere, ErrorCode::Forbidden);
    assert!(e.message.contains("scope: t"), "{e:?}");
}

/// The grant is read live: cleared between admission and the finish, the graft lands but is not
/// recorded (LANDED, UNRECORDED), and a cleared grant refuses the next approval.
#[test]
fn a_grant_cleared_after_admission_records_nothing() {
    let kb = Kb::new();
    kb.grant_s1(&["t"]);
    let uid = kb.designed("work", Some(&["none"]), "claude-session:s1");
    assert!(Kb::fire(&kb.coordinator(), &uid, "approve_design").moved);
    kb.approve(HEAD);
    let r = requested(ok(&kb.coordinator(), &land("staging")));
    claim(&kb, &r.id);
    ok(
        &kb.op,
        &json!({ "op": "session.strategy", "session": "s1" }),
    );
    let done = view(finish(&kb, &r.id, &landed_tail(), 0, &landed_result()).unwrap());
    let l = done.land.unwrap();
    assert!(l.recorded.is_empty(), "{l:?}");
    assert_eq!(l.unrecorded.len(), 1);
    assert_ne!(kb.status_of(&uid), "done");
    let status = view(ok(&kb.op, &json!({ "op": "exec.status", "id": r.id })));
    assert!(status.delivery_text.unwrap().contains("LANDED, UNRECORDED"));

    let second = kb.designed("more", Some(&["none"]), "claude-session:s1");
    assert!(!Kb::fire(&kb.coordinator(), &second, "approve_design").moved);
}

/// Only the session's main agent gets the grant: its subagents (whatever their role), a coordinator
/// grant token and the container credential do not; the operator needs none.
#[test]
fn only_the_session_s_main_agent_gets_its_grant() {
    let kb = Kb::new();
    kb.grant_s1(&["t"]);
    ok(
        &kb.op,
        &json!({ "op": "role.map", "agent_type": "lead", "role": "coordinator" }),
    );
    let uid = kb.designed("work", Some(&["none"]), "claude-session:s1");
    let token = match ok(
        &kb.op,
        &json!({ "op": "role.grant", "role": "coordinator", "agent": "c" }),
    ) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    for caller in [
        kb.ticket("s1", Some(("ag1", "lead"))),
        kb.ticket("s1", Some(("ag2", "implementer"))),
        kb.as_token(&token),
        kb.runner(),
    ] {
        match call(
            &caller,
            &json!({ "op": "workflow.fire", "uid": uid, "event": "approve_design" }),
        ) {
            Ok(Response::WorkflowMoved { outcome }) => assert!(!outcome.moved, "{outcome:?}"),
            Ok(other) => panic!("{other:?}"),
            Err(e) => assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}"),
        }
    }
    assert_eq!(kb.via_of(&uid, "approve_design"), None);
    kb.operator_approves(&uid);
    assert_eq!(
        kb.via_of(&uid, "approve_design"),
        None,
        "the operator needs no grant"
    );
}

/// `workflow.show` asked by the session's main agent says what it may do itself, under its grant.
#[test]
fn workflow_show_for_the_main_agent_reads_its_grant() {
    let kb = Kb::new();
    kb.grant_s1(&["t"]);
    let uid = kb.designed("work", Some(&["none"]), "claude-session:s1");
    let shown = |b: &LocalBackend| match ok(b, &json!({ "op": "workflow.show", "uid": uid })) {
        Response::Workflow { workflow } => workflow,
        other => panic!("{other:?}"),
    };
    let mine = shown(&kb.coordinator());
    assert_eq!(mine.next_role, "coordinator");
    assert!(
        mine.may_fire.contains(&"approve_design".to_owned()),
        "{mine:?}"
    );
    assert!(mine.via.is_some());
    let operator = shown(&kb.op);
    assert_eq!(operator.next_role, "operator");
    assert!(operator.via.is_none());
}
