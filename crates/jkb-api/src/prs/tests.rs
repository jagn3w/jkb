//! Pull request facts and the merged close, through the backend.

use serde_json::json;

use crate::{ApiError, Backend, ErrorCode, LocalBackend, Response};
use jkb_core::Db;

fn call(b: &LocalBackend, r: serde_json::Value) -> Result<Response, ApiError> {
    b.call(serde_json::from_value(crate::test_repo::in_repo(b, r)).expect("request parses"))
}

fn facts(b: &LocalBackend, uid: &str) -> super::PrFacts {
    match call(b, json!({ "op": "task.pr_facts", "uid": uid })).unwrap() {
        Response::PrFacts { facts } => facts,
        other => panic!("{other:?}"),
    }
}

fn status(b: &LocalBackend, uid: &str) -> String {
    match call(b, json!({ "op": "task.show", "uid": uid })).unwrap() {
        Response::Task { task, .. } => task.item.status.unwrap_or_default(),
        other => panic!("{other:?}"),
    }
}

/// A recorded number is read back beside the branch; a merge closes the task only when the client
/// established it, and a dry run writes nothing.
#[test]
fn a_task_closes_on_a_merge_its_client_established() {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    let uid = match call(
        &b,
        json!({ "op": "task.add", "text": "the work", "managed": true }),
    )
    .unwrap()
    {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    call(
        &b,
        json!({ "op": "task.start", "uid": uid, "take": { "owner": "box:1" },
                "place": { "branch": "feat", "repo": "proj" } }),
    )
    .unwrap();
    let before = facts(&b, &uid);
    assert_eq!((before.pr, before.branch.as_deref()), (None, Some("feat")));
    assert!(before.writable);
    assert!(!before.live_landing);
    // The location facet is read beside the history's branch, which a session started through the
    // op records in both places.
    assert_eq!(before.branch_facet.as_deref(), Some("feat"));

    call(
        &b,
        json!({ "op": "task.pr_record", "uid": uid, "number": 31 }),
    )
    .unwrap();
    assert_eq!(facts(&b, &uid).pr, Some(31));
    let e = call(
        &b,
        json!({ "op": "task.pr_record", "uid": uid, "number": 0 }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid);

    match call(&b, json!({ "op": "task.open_in_repo", "repo": "proj" })).unwrap() {
        Response::Uids { uids, .. } => assert_eq!(uids, vec![uid.clone()]),
        other => panic!("{other:?}"),
    }

    let close = |merged: &str, dry_run: bool| match call(
        &b,
        json!({ "op": "task.close_merged", "uid": uid, "merged": merged, "pr": 31,
                "dry_run": dry_run,
                "observed": { "live_landing": false, "pr": 31 } }),
    )
    .unwrap()
    {
        Response::Closed { refusal } => refusal,
        other => panic!("{other:?}"),
    };
    assert!(
        close("unknown", false).is_some(),
        "an unestablished merge holds"
    );
    assert_eq!(status(&b, &uid), "in_progress");
    assert_eq!(close("yes", true), None, "the dry run would close it");
    assert_eq!(status(&b, &uid), "in_progress", "and wrote nothing");
    // A history that moved since the client read it holds the task.
    let e = match call(
        &b,
        json!({ "op": "task.close_merged", "uid": uid, "merged": "yes", "pr": 31,
                "observed": { "live_landing": true } }),
    )
    .unwrap()
    {
        Response::Closed { refusal } => refusal,
        other => panic!("{other:?}"),
    };
    assert!(e.is_some_and(|r| r.contains("history changed")));
    assert_eq!(status(&b, &uid), "in_progress");
    let token = match call(
        &b,
        json!({ "op": "role.grant", "role": "implementer", "task": uid, "agent": "w" }),
    )
    .unwrap()
    {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    assert_eq!(close("yes", false), None);
    assert_eq!(status(&b, &uid), "done");
    // A pull request merging is a landing: the workflow parks, and the task's workers are done
    // (review round 5 — a PR close has no destination, and parked nothing).
    match call(&b, json!({ "op": "workflow.show", "uid": uid })).unwrap() {
        Response::Workflow { workflow } => assert_eq!(workflow.phase, "landed"),
        other => panic!("{other:?}"),
    }
    // And the task's facts say what landed it, which has no destination (review round 10).
    match call(&b, json!({ "op": "task.facts", "uid": uid })).unwrap() {
        Response::TaskState { state } => assert_eq!(
            state.landed.as_deref(),
            Some(&crate::sessions::LiveLanding::Merged {
                pr: 31,
                old_repository: false
            })
        ),
        other => panic!("{other:?}"),
    }
    let worker = LocalBackend::new(db).with_caller(crate::rbac::Caller::Token(token));
    let e = call(&worker, json!({ "op": "role.whoami" })).unwrap_err();
    assert_eq!(e.code, ErrorCode::Unauthorized, "{e:?}");
    match call(&b, json!({ "op": "task.open_in_repo", "repo": "proj" })).unwrap() {
        Response::Uids { uids, .. } => assert!(uids.is_empty()),
        other => panic!("{other:?}"),
    }
}

/// The close is held when the task was put back to work, or its pull request renamed, after the client
/// read its history — and goes ahead on the history as it now is.
#[test]
fn a_close_is_held_when_the_history_moved() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let uid = match call(
        &b,
        json!({ "op": "task.add", "text": "w", "managed": true }),
    )
    .unwrap()
    {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    for status in ["in_progress", "needs_review", "in_progress"] {
        call(
            &b,
            json!({ "op": "task.set", "uid": uid, "status": status }),
        )
        .unwrap();
    }
    call(
        &b,
        json!({ "op": "task.pr_record", "uid": uid, "number": 45 }),
    )
    .unwrap();
    let now = facts(&b, &uid);
    assert!(now.resumed_at.is_some());
    let close = |observed: serde_json::Value| match call(
        &b,
        json!({ "op": "task.close_merged", "uid": uid, "merged": "yes", "pr": 45,
                "dry_run": true, "observed": observed }),
    )
    .unwrap()
    {
        Response::Closed { refusal } => refusal,
        other => panic!("{other:?}"),
    };
    let stale_resume = close(json!({ "live_landing": false, "pr": 45 }));
    assert!(stale_resume.is_some_and(|r| r.contains("history changed")));
    let stale_pr = close(json!({ "live_landing": false, "pr": 31, "resumed_at": now.resumed_at }));
    assert!(stale_pr.is_some_and(|r| r.contains("history changed")));
    assert_eq!(
        close(json!({ "live_landing": false, "pr": 45, "resumed_at": now.resumed_at })),
        None
    );
}

fn landed(b: &LocalBackend, uid: &str) -> Option<crate::sessions::LiveLanding> {
    match call(b, json!({ "op": "task.facts", "uid": uid })).unwrap() {
        Response::TaskState { state } => state.landed.map(|l| *l),
        other => panic!("{other:?}"),
    }
}

/// The landing that speaks now is the newest one still standing: a PR merge after a held graft is
/// what closed the task, and nothing speaks once the task is put back to work — ticking it done
/// again is not a landing (review round 11).
#[test]
fn the_landing_that_speaks_is_the_newest_one_still_standing() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let add = |text: &str, under: Option<&str>| match call(
        &b,
        json!({ "op": "task.add", "text": text, "managed": true, "under": under }),
    )
    .unwrap()
    {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    let uid = add("the work", None);
    let child = add("a subtask", Some(&uid));
    call(
        &b,
        json!({ "op": "task.start", "uid": uid, "take": { "owner": "box:1" },
                "place": { "branch": "feat", "repo": "proj" } }),
    )
    .unwrap();
    // Grafted while a subtask is open: held, but the row is live.
    match call(
        &b,
        json!({ "op": "task.landed", "uid": uid,
                "landed": { "branch": "feat", "onto": "staging" } }),
    )
    .unwrap()
    {
        Response::Landing { landing } => assert!(landing.refusal.is_some(), "{landing:?}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        landed(&b, &uid),
        Some(crate::sessions::LiveLanding::Grafted {
            branch: "feat".into(),
            onto: "staging".into()
        })
    );
    call(
        &b,
        json!({ "op": "task.set", "uid": child, "status": "done" }),
    )
    .unwrap();
    call(
        &b,
        json!({ "op": "task.pr_record", "uid": uid, "number": 31 }),
    )
    .unwrap();
    let live = facts(&b, &uid).live_landing;
    match call(
        &b,
        json!({ "op": "task.close_merged", "uid": uid, "merged": "yes", "pr": 31,
                "observed": { "live_landing": live, "pr": 31 } }),
    )
    .unwrap()
    {
        Response::Closed { refusal } => assert_eq!(refusal, None),
        other => panic!("{other:?}"),
    }
    assert_eq!(status(&b, &uid), "done");
    assert_eq!(
        landed(&b, &uid),
        Some(crate::sessions::LiveLanding::Merged {
            pr: 31,
            old_repository: false
        }),
        "the merge that closed it, not the held graft before it"
    );
    // Put back to work, then ticked done: neither landing speaks.
    for s in ["open", "done"] {
        call(&b, json!({ "op": "task.set", "uid": uid, "status": s })).unwrap();
    }
    assert_eq!(landed(&b, &uid), None);
}

/// A *no pull request* answer is read back with the branch and remote tip it was asked at, the
/// latest one standing; it is not a landing, and a tip that is not an object name is refused.
#[test]
fn a_recorded_none_is_read_back_with_what_it_was_asked_at() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let uid = match call(
        &b,
        json!({ "op": "task.add", "text": "w", "managed": true }),
    )
    .unwrap()
    {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    call(
        &b,
        json!({ "op": "task.start", "uid": uid, "take": { "owner": "box:1" },
                "place": { "branch": "feat", "repo": "proj" } }),
    )
    .unwrap();
    assert_eq!(facts(&b, &uid).pr_absent, None, "never asked");
    call(
        &b,
        json!({ "op": "task.pr_absent", "uid": uid, "branch": "feat" }),
    )
    .unwrap();
    let head = "0123456789abcdef0123456789abcdef01234567";
    call(
        &b,
        json!({ "op": "task.pr_absent", "uid": uid, "branch": "feat", "remote_head": head }),
    )
    .unwrap();
    let after = facts(&b, &uid);
    assert_eq!(
        after.pr_absent,
        Some(super::PrAbsent {
            branch: "feat".to_owned(),
            remote_head: Some(head.to_owned()),
        }),
        "the latest answer stands"
    );
    assert_eq!(
        (after.pr, after.branch.as_deref(), after.live_landing),
        (None, Some("feat"), false),
        "an answer of none is not a landing and moves no branch"
    );
    assert_eq!(status(&b, &uid), "in_progress");
    // About another branch than the one the task is on: refused, and the task's branch stays.
    let e = call(
        &b,
        json!({ "op": "task.pr_absent", "uid": uid, "branch": "elsewhere", "remote_head": head }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Stale, "{e:?}");
    let still = facts(&b, &uid);
    assert_eq!(still.branch.as_deref(), Some("feat"));
    assert_eq!(still.pr_absent, after.pr_absent);
    // Re-worked on another branch: an answer about the old one is refused, and the one recorded
    // does not speak for the new branch (the client compares the branch).
    call(
        &b,
        json!({ "op": "task.locate", "uid": uid, "owner": "box:1",
                "place": { "branch": "next", "repo": "proj" } }),
    )
    .unwrap();
    let e = call(
        &b,
        json!({ "op": "task.pr_absent", "uid": uid, "branch": "feat" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Stale, "{e:?}");
    let moved = facts(&b, &uid);
    assert_eq!(moved.branch.as_deref(), Some("next"));
    assert_eq!(moved.pr_absent.map(|a| a.branch).as_deref(), Some("feat"));
    for bad in ["", "not-hex", &"a".repeat(65)] {
        let e = call(
            &b,
            json!({ "op": "task.pr_absent", "uid": uid, "branch": "next", "remote_head": bad }),
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::Invalid, "{bad:?}");
    }
}

fn history(b: &LocalBackend, uid: &str) -> Vec<crate::tasks::HistoryEntry> {
    match call(b, json!({ "op": "task.why", "uid": uid })).unwrap() {
        Response::History { entries, .. } => entries,
        other => panic!("{other:?}"),
    }
}

/// A close naming the commit its evidence rests on (`jkb task reconcile --confirm`) records it as
/// the transition's commit, and names no land target: trunk does not become a staging branch with
/// landed work. A malformed head is refused before anything is written, and a payload without one
/// means what it always did.
#[test]
fn a_close_records_the_head_its_evidence_rests_on() {
    const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    let started = |text: &str| {
        let uid = match call(
            &b,
            json!({ "op": "task.add", "text": text, "managed": true }),
        )
        .unwrap()
        {
            Response::Added { added } => added.uid,
            other => panic!("{other:?}"),
        };
        call(
            &b,
            json!({ "op": "task.start", "uid": uid, "take": { "owner": "box:1" },
                    "place": { "branch": "feat", "repo": "proj" } }),
        )
        .unwrap();
        uid
    };
    let close = |uid: &str, head: serde_json::Value| {
        let mut ask = json!({ "op": "task.close_merged", "uid": uid, "merged": "yes",
                              "observed": { "live_landing": false } });
        if !head.is_null() {
            ask["head"] = head;
        }
        call(&b, ask)
    };

    let uid = started("reconciled");
    let before = history(&b, &uid).len();
    for bad in [
        "0123456",
        "0123456789ABCDEF0123456789ABCDEF01234567",
        "0123456789abcdef0123456789abcdef0123456z",
        "main",
    ] {
        let e = close(&uid, json!(bad)).unwrap_err();
        assert_eq!(e.code, ErrorCode::Invalid, "{bad}: {e:?}");
    }
    assert_eq!(status(&b, &uid), "in_progress");
    assert_eq!(
        history(&b, &uid).len(),
        before,
        "a refused head wrote nothing"
    );

    match close(&uid, json!(HEAD)).unwrap() {
        Response::Closed { refusal } => assert_eq!(refusal, None),
        other => panic!("{other:?}"),
    }
    assert_eq!(status(&b, &uid), "done");
    let last = history(&b, &uid).pop().unwrap();
    assert_eq!(last.event, "observed_landed");
    assert_eq!(last.commit.as_deref(), Some(HEAD));
    assert_eq!((last.onto, last.pr), (None, None));
    for branch in ["main", "feat"] {
        let state = db
            .read(move |c| jkb_core::staging::ci_state(c, "proj", branch))
            .unwrap();
        assert!(state.landings.is_empty(), "{branch}: {:?}", state.landings);
    }

    // Without `head`, as an older client sends it: closed, with no commit recorded.
    let plain = started("closed the old way");
    match close(&plain, serde_json::Value::Null).unwrap() {
        Response::Closed { refusal } => assert_eq!(refusal, None),
        other => panic!("{other:?}"),
    }
    assert_eq!(status(&b, &plain), "done");
    assert_eq!(history(&b, &plain).pop().unwrap().commit, None);
}

/// **A number recorded before a forge move is the earlier repository's.** `task.pr_facts` gives it
/// only as `old_pr`, so no client looks it up in the new repository; a client that still observed
/// it is held as inconsistent; and every display marks it rather than show a bare number.
#[test]
fn a_number_recorded_before_a_forge_move_is_retired_everywhere() {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    let add = |text: &str| match call(
        &b,
        json!({ "op": "task.add", "text": text, "managed": true }),
    )
    .unwrap()
    {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    let (open, merged) = (add("in review"), add("merged"));
    for (uid, n) in [(&open, 5), (&merged, 31)] {
        call(
            &b,
            json!({ "op": "task.start", "uid": uid, "take": { "owner": "box:1" },
                    "place": { "branch": format!("feat-{n}"), "repo": "proj" } }),
        )
        .unwrap();
        call(
            &b,
            json!({ "op": "task.pr_record", "uid": uid, "number": n }),
        )
        .unwrap();
    }
    match call(
        &b,
        json!({ "op": "task.close_merged", "uid": merged, "merged": "yes", "pr": 31,
                "observed": { "live_landing": false, "pr": 31 } }),
    )
    .unwrap()
    {
        Response::Closed { refusal } => assert_eq!(refusal, None),
        other => panic!("{other:?}"),
    }
    db.write_txn("operator", |c, m| {
        jkb_core::repo_forge::set(
            c,
            m,
            "proj",
            Some((
                jkb_types::forge::ForgeId::parse("github:o/proj").unwrap(),
                2,
            )),
            true,
            "operator",
        )
    })
    .unwrap();

    let f = facts(&b, &open);
    assert_eq!((f.pr, f.old_pr), (None, Some(5)));
    // A client that read the old number before the move is held, and nothing is written.
    match call(
        &b,
        json!({ "op": "task.close_merged", "uid": open, "merged": "yes", "pr": 5,
                "observed": { "live_landing": false, "pr": 5 } }),
    )
    .unwrap()
    {
        Response::Closed { refusal } => {
            assert!(refusal.is_some_and(|r| r.contains("history changed")));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(status(&b, &open), "in_progress");

    assert_marked_everywhere(&b, &open);
    // The landing that closed the merged task is the earlier repository's pull request.
    match call(&b, json!({ "op": "task.facts", "uid": merged })).unwrap() {
        Response::TaskState { state } => assert_eq!(
            state.landed.as_deref(),
            Some(&crate::sessions::LiveLanding::Merged {
                pr: 31,
                old_repository: true
            })
        ),
        other => panic!("{other:?}"),
    }
}

/// `task.show` and `task.why` mark `uid`'s PR #5 row as the old repository's; the timeline's landing
/// and status events say so.
fn assert_marked_everywhere(b: &LocalBackend, uid: &str) {
    // task.show and task.why mark the row; the timeline's landing and status events say so.
    match call(b, json!({ "op": "task.show", "uid": uid })).unwrap() {
        Response::Task { task, .. } => {
            let row = task.transitions.iter().find(|r| r.pr == Some(5)).unwrap();
            assert!(row.old_repository);
        }
        other => panic!("{other:?}"),
    }
    match call(b, json!({ "op": "task.why", "uid": uid })).unwrap() {
        Response::History { entries, .. } => {
            let row = entries.iter().find(|r| r.pr == Some(5)).unwrap();
            assert!(row.old_repository);
            assert!(entries
                .iter()
                .filter(|r| r.pr.is_none())
                .all(|r| !r.old_repository));
        }
        other => panic!("{other:?}"),
    }
    match call(b, json!({ "op": "timeline.task", "uid": uid })).unwrap() {
        Response::TimelineTask { task } => {
            assert_eq!(
                (
                    task.timeline.landing.pr,
                    task.timeline.landing.pr_old_repository
                ),
                (Some(5), true)
            );
            let e = task
                .timeline
                .events
                .iter()
                .find(|e| e.detail.as_deref().is_some_and(|d| d.contains("PR #5")))
                .unwrap();
            assert!(e.old_repository);
            assert!(
                e.detail
                    .as_deref()
                    .is_some_and(|d| d.ends_with(", PR #5 (old repository)")),
                "{:?}",
                e.detail
            );
        }
        other => panic!("{other:?}"),
    }
}
