//! The operator's changes reach the sessions they affect, through `Api::handle`: every op
//! [`crate::tests::notice_class`] calls `Posts`, run as the operator, writes an operator notice, and
//! a sample of the silent admin ops writes none.

use std::collections::BTreeSet;

use super::*;
use crate::tests::{notice_class, samples, NoticeClass};
use crate::Request;

/// The swarm's session: the coordinator's main agent, whose designer is bound to the lead.
const SESSION: &str = "swarm";

/// Every notice row, `(session, change)`, oldest first.
fn notices(s: &Swarm) -> Vec<(String, String)> {
    s.kb.db
        .read(|c| {
            Ok(
                c.prepare("SELECT session, change FROM operator_notices ORDER BY id")?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?,
            )
        })
        .unwrap()
}

/// The lead under `coordinated`, its design submitted by the swarm's designer declaring no operator
/// decision; the swarm's session is live.
fn submitted() -> Swarm {
    let s = Swarm::at_design();
    ok(
        &s.kb.op,
        json!({ "op": "workflow.set", "uid": s.lead, "strategy": "coordinated" }),
    );
    let des = || s.as_agent(Some(("d1", "jkb-designer")));
    ok(&des(), json!({ "op": "role.bind", "uid": s.lead }));
    let m = Swarm::moved(ok(
        &des(),
        json!({ "op": "workflow.fire", "uid": s.lead, "event": "submit_design",
                "decisions": ["none"] }),
    ));
    assert!(m.moved && m.phase == "design_review", "{m:?}");
    s.kb.db
        .write_txn("t", |c, _| {
            c.execute(
                "INSERT INTO claude_sessions (session, pid, instance, cwd, started_at, \
                     start_source, seen_at, process_started_at) \
                 VALUES ('swarm', '7', 'h#b', '/w', 1, 'startup', 1, 1)",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    s
}

/// `r` as the operator, and the notice rows it added.
fn as_operator(s: &Swarm, r: Value) -> Vec<(String, String)> {
    let before = notices(s).len();
    ok(&s.kb.op, r);
    notices(s).split_off(before)
}

#[test]
fn every_op_that_posts_writes_a_notice_when_the_operator_runs_it() {
    let s = submitted();
    assert!(
        notices(&s).is_empty(),
        "nothing the operator did yet tells anyone: {:?}",
        notices(&s)
    );
    let one = |change: &str| vec![(SESSION.to_owned(), change.to_owned())];
    let mut ran: BTreeSet<&str> = BTreeSet::new();
    let mut check = |op: &'static str, r: Value, change: &str| {
        assert_eq!(as_operator(&s, r), one(change), "{op}");
        ran.insert(op);
    };

    // The coordinator's approval tells nobody; the operator's revisit of it does.
    s.fire("approve_design");
    assert!(notices(&s).is_empty(), "{:?}", notices(&s));
    let row = match ok(
        &s.kb.op,
        json!({ "op": "workflow.approvals", "task": s.lead }),
    ) {
        Response::Approvals { approvals } => approvals[0].row,
        other => panic!("{other:?}"),
    };
    check(
        "workflow.revisit",
        json!({ "op": "workflow.revisit", "uid": s.lead, "approval": row, "note": "again" }),
        "workflow",
    );
    check(
        "workflow.fire",
        json!({ "op": "workflow.fire", "uid": s.lead, "event": "reject_design" }),
        "workflow",
    );
    check(
        "workflow.set",
        json!({ "op": "workflow.set", "uid": s.lead, "strategy": "autonomous" }),
        "task_strategy",
    );
    check(
        "session.strategy",
        json!({ "op": "session.strategy", "session": SESSION, "strategy": "coordinated",
                "repos": [REPO] }),
        "session_strategy",
    );
    check(
        "session.autonomy",
        json!({ "op": "session.autonomy", "session": SESSION, "on": true, "repo": REPO }),
        "session_autonomy",
    );
    check(
        "session.gate.set",
        json!({ "op": "session.gate.set", "session": SESSION, "gate": "ci" }),
        "session_gate",
    );
    check(
        "role.map",
        json!({ "op": "role.map", "agent_type": "notice-test-agent", "role": "reviewer" }),
        "role_map",
    );
    check(
        "workflow.agent_copy",
        json!({ "op": "workflow.agent_copy", "from": "swarm-implementer" }),
        "agent_template",
    );
    check(
        "workflow.agent_set",
        json!({ "op": "workflow.agent_set", "name": "swarm-implementer",
                "edit": { "describe": "Builds one group." } }),
        "agent_template",
    );

    // Exactly the ops the class calls `Posts` were run here.
    let posts: BTreeSet<&str> = samples()
        .iter()
        .filter(|r| notice_class(r) == NoticeClass::Posts)
        .map(Request::op)
        .collect();
    assert_eq!(ran, posts);

    // The same settings again tell nobody.
    for r in [
        json!({ "op": "session.gate.set", "session": SESSION, "gate": "ci" }),
        json!({ "op": "role.map", "agent_type": "notice-test-agent", "role": "reviewer" }),
        json!({ "op": "session.autonomy", "session": SESSION, "on": true, "repo": REPO }),
        json!({ "op": "session.strategy", "session": SESSION, "strategy": "coordinated",
                "repos": [REPO], "preview": true }),
    ] {
        assert!(as_operator(&s, r.clone()).is_empty(), "{r}");
    }
}

#[test]
fn a_sample_of_silent_admin_ops_writes_no_notice() {
    let s = submitted();
    for r in [
        json!({ "op": "workflow.define", "name": "mine", "describe": "Mine.",
                "spec": { "graph": "direct" } }),
        json!({ "op": "role.grant", "role": "reviewer", "agent": "someone" }),
        json!({ "op": "workflow.declare", "uid": s.lead, "decisions": ["security"] }),
        json!({ "op": "task.add", "text": "another" }),
        json!({ "op": "session.rename", "session": SESSION, "name": "the swarm" }),
    ] {
        let op = r["op"].as_str().unwrap().to_owned();
        let parsed: Request = serde_json::from_value(r.clone()).unwrap();
        assert_eq!(notice_class(&parsed), NoticeClass::Silent, "{op}");
        assert!(as_operator(&s, r).is_empty(), "{op}");
    }
}
