//! The session ops through the backend, as the CLI drives them: each write is a compare-and-set on the
//! owner the caller judged, and a client under file roots is held to them like every task write.

use serde_json::json;

use crate::{ApiError, Backend, ErrorCode, LocalBackend, Response, SessionStateIs};
use jkb_core::Db;

fn call(b: &LocalBackend, r: serde_json::Value) -> Result<Response, ApiError> {
    b.call(serde_json::from_value(crate::test_repo::in_repo(b, r)).expect("request parses"))
}

fn add(b: &LocalBackend, text: &str) -> String {
    match call(
        b,
        json!({ "op": "task.add", "text": text, "managed": true }),
    )
    .unwrap()
    {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    }
}

fn facts(b: &LocalBackend, uid: &str) -> super::TaskState {
    match call(b, json!({ "op": "task.facts", "uid": uid })).unwrap() {
        Response::TaskState { state } => state,
        other => panic!("{other:?}"),
    }
}

fn taken(r: Response) -> bool {
    match r {
        Response::Taken { taken } => taken,
        other => panic!("{other:?}"),
    }
}

fn start_on(
    b: &LocalBackend,
    uid: &str,
    owner: &str,
    displace: Option<&str>,
    branch: &str,
    onto: &str,
) -> Result<bool, ApiError> {
    call(
        b,
        json!({ "op": "task.start", "uid": uid,
                "take": { "owner": owner, "displace": displace },
                "place": { "branch": branch, "repo": "proj", "onto": onto } }),
    )
    .map(taken)
}

fn start(
    b: &LocalBackend,
    uid: &str,
    owner: &str,
    displace: Option<&str>,
) -> Result<bool, ApiError> {
    start_on(b, uid, owner, displace, "feat", "batch")
}

/// `task.start` takes the claim, sets the location facets and records the branch and land target in
/// the history — and `task.facts` reads all of it back in one answer.
#[test]
fn a_start_claims_and_records_where_the_work_is() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let uid = add(&b, "do the thing +tasks/x");
    let before = facts(&b, &uid);
    assert_eq!(
        (before.status.as_str(), before.claim.as_deref()),
        ("open", None)
    );
    assert_eq!(before.start_refusal, None);

    assert!(start(&b, &uid, "host:1", None).unwrap());
    let after = facts(&b, &uid);
    assert_eq!(after.claim.as_deref(), Some("host:1"));
    assert_eq!(after.status, "in_progress");
    assert_eq!(after.tags["branch"], ["feat"]);
    assert_eq!(after.tags["repo"], ["proj"]);
    assert_eq!(after.land_target.as_deref(), Some("batch"));
    assert_eq!(
        after.start_refusal, None,
        "an unfinished task reports no refusal: whether it can be started depends on who asks"
    );

    let Response::BranchTasks { tasks } =
        call(&b, json!({ "op": "task.by_branch", "repo": "proj" })).unwrap()
    else {
        panic!("expected tasks")
    };
    let t = &tasks["feat"];
    assert_eq!(t.len(), 1);
    assert_eq!(
        (t[0].uid.as_str(), t[0].onto.as_deref()),
        (uid.as_str(), Some("batch"))
    );
    assert_eq!(
        t[0].title, "do the thing",
        "each row carries its task's title"
    );
    // A second task on the same branch is listed beside the first, in id order, not in its place.
    let second = add(&b, "same branch +tasks/x");
    assert!(start(&b, &second, "host:2", None).unwrap());
    let Response::BranchTasks { tasks } =
        call(&b, json!({ "op": "task.by_branch", "repo": "proj" })).unwrap()
    else {
        panic!("expected tasks")
    };
    let uids: Vec<&str> = tasks["feat"].iter().map(|t| t.uid.as_str()).collect();
    assert_eq!(uids, [uid.as_str(), second.as_str()]);
    let Response::BranchTasks { tasks } =
        call(&b, json!({ "op": "task.by_branch", "repo": "other" })).unwrap()
    else {
        panic!("expected tasks")
    };
    assert!(tasks.is_empty());
}

/// **The compare-and-set.** A takeover names the owner the caller judged; if the claim moved since —
/// or appeared where the caller saw none — nothing is written: not the claim, not the facets, not the
/// land target.
#[test]
fn a_takeover_of_an_owner_that_changed_writes_nothing() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let uid = add(&b, "contested +tasks/x");
    assert!(start(&b, &uid, "host:1", None).unwrap());
    // The caller judged `host:9` gone, but the claim is `host:1`'s.
    assert!(!start_on(&b, &uid, "host:2", Some("host:9"), "other", "elsewhere").unwrap());
    // The caller saw no claim, and there is one now.
    assert!(!start_on(&b, &uid, "host:2", None, "other", "elsewhere").unwrap());
    let f = facts(&b, &uid);
    assert_eq!(f.claim.as_deref(), Some("host:1"));
    assert_eq!(f.tags["branch"], ["feat"]);
    assert_eq!(f.land_target.as_deref(), Some("batch"));

    // A takeover of the owner actually there succeeds.
    assert!(start(&b, &uid, "host:2", Some("host:1")).unwrap());
    assert_eq!(facts(&b, &uid).claim.as_deref(), Some("host:2"));

    // Kept: no claim change, only the location — and only while the claim is still the one kept.
    let keep = |kept: &str, branch: &str| {
        call(
            &b,
            json!({ "op": "task.start", "uid": uid, "keep": kept,
                    "place": { "branch": branch, "repo": "proj" } }),
        )
        .map(taken)
        .unwrap()
    };
    assert!(!keep("host:1", "stale"), "the kept claim moved on");
    assert_eq!(facts(&b, &uid).tags["branch"], ["feat"]);
    assert!(keep("host:2", "feat2"));
    let f = facts(&b, &uid);
    assert_eq!(f.claim.as_deref(), Some("host:2"));
    assert_eq!(f.tags["branch"], ["feat2"]);

    // Exactly one of take and keep.
    for bad in [
        json!({ "op": "task.start", "uid": uid, "place": { "branch": "x", "repo": "proj" } }),
        json!({ "op": "task.start", "uid": uid, "keep": "host:2", "take": { "owner": "host:2" },
                "place": { "branch": "x", "repo": "proj" } }),
    ] {
        let e = call(&b, bad.clone()).unwrap_err();
        assert_eq!(e.code, ErrorCode::Invalid, "{bad}: {e:?}");
    }
    assert_eq!(facts(&b, &uid).tags["branch"], ["feat2"]);
}

/// `task.take` is `task work`'s claim: its start transition carries no branch or land target, a
/// same-owner retake is not an error — and it writes no location. `task.locate` does, once the
/// worktree exists, noting the branch and land target, and only for the owner that holds the claim,
/// so a displaced run's late write changes nothing.
#[test]
fn a_take_claims_and_a_locate_records_the_holder_s_place() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let uid = add(&b, "work it +tasks/x");
    let take = |owner: &str, displace: Option<&str>, branch: &str| {
        call(
            &b,
            json!({ "op": "task.take", "uid": uid,
                    "take": { "owner": owner, "displace": displace },
                    "place": { "branch": branch, "repo": "proj", "onto": "batch" } }),
        )
        .map(taken)
    };
    let locate = |owner: &str, branch: &str| {
        call(
            &b,
            json!({ "op": "task.locate", "uid": uid, "owner": owner,
                    "place": { "branch": branch, "repo": "proj", "onto": "batch" } }),
        )
        .map(taken)
        .unwrap()
    };
    let history = || match call(&b, json!({ "op": "task.why", "uid": uid })).unwrap() {
        Response::History { entries, .. } => entries,
        other => panic!("{other:?}"),
    };
    assert!(take("session:1:~/w", None, "task/w").unwrap());
    let f = facts(&b, &uid);
    assert_eq!(
        (f.claim.as_deref(), f.land_target),
        (Some("session:1:~/w"), None),
        "a take names no branch and no land target: nothing is there yet"
    );
    assert!(!f.tags.contains_key("branch"), "a take writes no location");
    assert!(history()
        .iter()
        .all(|e| e.branch.is_none() && e.onto.is_none()));
    assert!(locate("session:1:~/w", "task/w"));
    let f = facts(&b, &uid);
    assert_eq!(f.tags["branch"], ["task/w"]);
    assert_eq!(f.tags["repo"], ["proj"]);
    assert_eq!(
        f.land_target.as_deref(),
        Some("batch"),
        "the locate labels the history"
    );
    let labelled = history().len();
    assert!(locate("session:1:~/w", "task/w"));
    assert_eq!(
        history().len(),
        labelled,
        "an unchanged place adds no entry"
    );
    assert!(
        take("session:1:~/w", Some("session:1:~/w"), "task/w").unwrap(),
        "a resume re-takes its own claim"
    );
    // Another run took over and recorded its place; the displaced one's late locate changes nothing.
    assert!(take("session:2:~/v", Some("session:1:~/w"), "task/v").unwrap());
    assert!(locate("session:2:~/v", "task/v"));
    assert!(!locate("session:1:~/w", "task/w"));
    assert_eq!(facts(&b, &uid).tags["branch"], ["task/v"]);
    // A session's claim says where it lands.
    let e = call(
        &b,
        json!({ "op": "task.take", "uid": uid, "take": { "owner": "session:2:~/v" },
                "place": { "branch": "task/v", "repo": "proj" } }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid);
}

/// A terminal task cannot be started: the lifecycle's refusal is what `task.facts` reports and what a
/// write returns.
#[test]
fn a_finished_task_is_not_started() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let uid = add(&b, "finished +tasks/x");
    call(
        &b,
        json!({ "op": "task.set", "uid": uid, "status": "done" }),
    )
    .unwrap();
    let f = facts(&b, &uid);
    assert!(f.terminal);
    assert!(f.start_refusal.is_some());
    let e = start(&b, &uid, "host:1", None).unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert_eq!(facts(&b, &uid).tags.get("branch"), None, "nothing written");
}

fn abandon(b: &LocalBackend, uid: &str, observed: Option<&str>) -> super::Abandoned {
    match call(
        b,
        json!({ "op": "task.abandon", "uid": uid, "observed": observed }),
    )
    .unwrap()
    {
        Response::Abandoned { abandoned } => abandoned,
        other => panic!("{other:?}"),
    }
}

/// `task.abandon` releases the claim it was told about and reopens — and changes nothing when the
/// claim is not the one the caller judged, including a claim that appeared after it looked.
#[test]
fn an_abandon_releases_only_the_judged_claim() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let uid = add(&b, "drop it +tasks/x");
    assert!(start(&b, &uid, "host:1", None).unwrap());

    let a = abandon(&b, &uid, Some("host:9"));
    assert_eq!(
        (a.released, a.reopened, a.status.as_str()),
        (false, false, "in_progress")
    );
    assert_eq!(facts(&b, &uid).claim.as_deref(), Some("host:1"));

    let a = abandon(&b, &uid, None);
    assert!(!a.released && !a.reopened, "a claim nobody judged stays");

    // The judged claim went, and nobody holds the task: it is reopened as asked.
    call(
        &b,
        json!({ "op": "task.release", "uid": uid, "owner": "host:1" }),
    )
    .unwrap();
    let a = abandon(&b, &uid, Some("host:1"));
    assert_eq!(
        (a.released, a.reopened, a.status.as_str()),
        (true, true, "open")
    );
    assert!(start(&b, &uid, "host:1", None).unwrap());

    let a = abandon(&b, &uid, Some("host:1"));
    assert_eq!(
        (a.released, a.reopened, a.status.as_str()),
        (true, true, "open")
    );
    let f = facts(&b, &uid);
    assert_eq!((f.claim, f.land_target), (None, None));

    // A finished task is left finished.
    assert!(start(&b, &uid, "host:1", None).unwrap());
    call(
        &b,
        json!({ "op": "task.set", "uid": uid, "status": "done" }),
    )
    .unwrap();
    let a = abandon(&b, &uid, facts(&b, &uid).claim.as_deref());
    assert_eq!(
        (a.released, a.reopened, a.status.as_str()),
        (true, false, "done")
    );
}

/// Claim `uid` for `owner` through `task.claim`, as a SCHEDULER pass would, and say it was acquired.
fn claim_for(b: &LocalBackend, uid: &str, owner: &str) {
    match call(b, json!({ "op": "task.claim", "uid": uid, "owner": owner })).unwrap() {
        Response::Claimed { claimed } => assert!(claimed.acquired, "{claimed:?}"),
        other => panic!("{other:?}"),
    }
}

/// A task that was **unclaimed** when `jkb task abandon` looked, and claimed while it was removing the
/// session, is left to its new holder: not reopened, its land target kept, the claim untouched.
///
/// The CLI states "nothing was held" as `observed: None`. Guarding the reopen only when a claim had
/// been observed skipped the check for exactly this case, and the reopen then wrote `open` under a live
/// claim — the claimed-but-open state the claim model forbids — and cleared the land target the new
/// worker's `jkb task land` needs. The decision is taken in the op's transaction, against the claim as
/// it is then.
#[test]
fn an_abandon_that_saw_no_claim_leaves_one_taken_meanwhile() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let uid = add(&b, "claimed during the abandon +tasks/x");
    assert!(start(&b, &uid, "host:1", None).unwrap());
    // `doctor --fix` or `task release` freed it: in a session, in progress, held by nobody.
    call(
        &b,
        json!({ "op": "task.release", "uid": uid, "owner": "host:1" }),
    )
    .unwrap();
    let observed = facts(&b, &uid).claim;
    assert_eq!(observed, None);

    // ...and while the abandon runs its git subprocesses, the SCHEDULER claims it.
    claim_for(&b, &uid, "host:7");

    let a = abandon(&b, &uid, observed.as_deref());
    assert_eq!(
        (a.released, a.reopened, a.status.as_str()),
        (false, false, "in_progress")
    );
    let f = facts(&b, &uid);
    assert_eq!(f.claim.as_deref(), Some("host:7"), "the new claim stands");
    assert_eq!(
        f.land_target.as_deref(),
        Some("batch"),
        "and the land target its worker will land on"
    );
}

/// The gate is read through the daemon and never written: there is no op that stores one. (A
/// session's landing gate, `session.gate.*`, is another thing: which tier a landing runs, not the
/// repository's gate command.)
#[test]
fn the_gate_is_read_only() {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    let gate = |repo: &str| match call(&b, json!({ "op": "repo.gate", "repo": repo })).unwrap() {
        Response::Gate { gate } => gate,
        other => panic!("{other:?}"),
    };
    assert_eq!(gate("proj"), None);
    db.write_txn("t", |c, m| {
        let id = jkb_core::ns::ensure(c, m, "repos/proj")?;
        jkb_core::ns::set_metadata(c, m, id, &json!({ "gate": "make test", "type": "repo" }))
    })
    .unwrap();
    assert_eq!(gate("proj").as_deref(), Some("make test"));
    // The repository in any ASCII case: the `PROJ` spelling of the `proj` checkout reads its gate.
    assert_eq!(gate("PROJ").as_deref(), Some("make test"));
    assert_eq!(gate("Proj").as_deref(), Some("make test"));
    assert!(call(&b, json!({ "op": "repo.gate", "repo": "pr\u{f6}j" })).is_err());
    assert!(
        crate::Request::OPS.iter().all(|op| !op.contains("gate")
            || *op == "repo.gate"
            || op.starts_with("session.gate.")),
        "no op stores a gate"
    );
}

/// Every name a session op stores is bounded, free of control characters, and — for a branch and a
/// land target — not one git would read as an option; an owner is held to the claim ops' own limit. A refused write
/// changes nothing.
#[test]
fn malformed_session_fields_are_refused() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let uid = add(&b, "bounded +tasks/x");
    let long = "b".repeat(super::MAX_NAME_BYTES + 1);
    for place in [
        json!({ "branch": "", "repo": "r", "onto": "o" }),
        json!({ "branch": long, "repo": "r", "onto": "o" }),
        json!({ "branch": "b\nx", "repo": "r", "onto": "o" }),
        json!({ "branch": "b", "repo": "r", "onto": "" }),
        json!({ "branch": "b", "repo": "", "onto": "o" }),
        // Names git would read as options (`location::valid_ref`, the rule every land-target writer
        // applies).
        json!({ "branch": "b", "repo": "r", "onto": "--upload-pack=x" }),
        json!({ "branch": "-b", "repo": "r", "onto": "o" }),
    ] {
        for op in ["task.take", "task.start"] {
            let e = call(
                &b,
                json!({ "op": op, "uid": uid, "take": { "owner": "host:1" }, "place": place }),
            )
            .unwrap_err();
            assert_eq!(e.code, ErrorCode::Invalid, "{op} {place}: {e:?}");
        }
    }
    let e = call(&b, json!({ "op": "task.by_branch", "repo": "" })).unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid);
    let e = start(
        &b,
        &uid,
        &"o".repeat(crate::tasks::MAX_OWNER_BYTES + 1),
        None,
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid);
    let f = facts(&b, &uid);
    assert!(!f.tags.contains_key("branch"));
    assert_eq!(f.claim, None);
    let e = call(&b, json!({ "op": "task.facts", "uid": "task:nope" })).unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
}

/// `session.state` answers from the registry: unknown, live, ended — a closed set on the wire, so a
/// state a newer daemon added fails to decode rather than reading as one of these.
#[test]
fn a_session_state_is_read_from_the_registry() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let state = || match call(&b, json!({ "op": "session.state", "session": "s1" })).unwrap() {
        Response::SessionIs { state } => state,
        other => panic!("{other:?}"),
    };
    assert_eq!(state(), SessionStateIs::Unknown);
    call(
        &b,
        json!({ "op": "session.started", "session": "s1", "source": "startup",
                "pid": "1", "instance": "h" }),
    )
    .unwrap();
    assert_eq!(state(), SessionStateIs::Live);
    call(
        &b,
        json!({ "op": "session.ended", "session": "s1", "reason": "other",
                "pid": "1", "instance": "h" }),
    )
    .unwrap();
    assert_eq!(state(), SessionStateIs::Ended);
    assert_eq!(
        serde_json::to_value(SessionStateIs::Ended).unwrap(),
        json!("ended")
    );
    assert!(serde_json::from_value::<Response>(
        json!({ "result": "session_is", "state": "suspended" })
    )
    .is_err());
    for bad in ["", "a b", "a:b"] {
        let e = call(&b, json!({ "op": "session.state", "session": bad })).unwrap_err();
        assert_eq!(e.code, ErrorCode::Invalid, "{bad:?}");
    }
}

/// **A claim is compared as stored.** An owner written in a spelling `AgentId` would render differently
/// (`host:007` renders `host:7`) is reported verbatim by `task.facts`, so sending it back as
/// `displace` or `observed` matches it — a re-rendered owner never would, and the verb would loop on
/// "run it again" for ever.
#[test]
fn a_claim_in_a_non_canonical_spelling_is_compared_as_stored() {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    let uid = add(&b, "legacy claim +tasks/x");
    // Written below the ops, as an older binary or a hand edit could have left it.
    let plant = |db: &Db| {
        let uid = uid.clone();
        db.write_txn("t", move |c, m| {
            let id = jkb_core::task::resolve_ref(c, &uid)?.expect("task");
            jkb_core::claim::claim(c, m, id, "host:007")?;
            Ok(())
        })
        .unwrap();
    };
    plant(&db);
    let held = facts(&b, &uid).claim.unwrap();
    assert_eq!(held, "host:007");
    assert!(start(&b, &uid, "host:1", Some(&held)).unwrap());
    assert_eq!(facts(&b, &uid).claim.as_deref(), Some("host:1"));

    call(
        &b,
        json!({ "op": "task.release", "uid": uid, "owner": "host:1" }),
    )
    .unwrap();
    plant(&db);
    let a = abandon(&b, &uid, Some("host:007"));
    assert!(a.reopened, "the stored claim was released: {a:?}");
    assert_eq!(facts(&b, &uid).claim, None);
}

/// **A claim is taken only in the spelling it is stored in.** `host:007` is stored
/// `host:7`, so a worker that took it under the first spelling could never release or
/// compare-and-set its own claim again. Each op that takes a claim refuses it, before writing.
#[test]
fn a_claim_is_taken_only_in_its_stored_spelling() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let uid = add(&b, "spelled +tasks/x");
    let odd = "host:007";
    let refused = |r: Result<Response, ApiError>| {
        let e = r.expect_err("a non-canonical owner is refused");
        assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    };
    refused(call(
        &b,
        json!({ "op": "task.claim", "uid": uid, "owner": odd }),
    ));
    refused(call(
        &b,
        json!({ "op": "task.start", "uid": uid, "take": { "owner": odd },
                "place": { "branch": "feat", "repo": "proj", "onto": "batch" } }),
    ));
    refused(call(
        &b,
        json!({ "op": "task.take", "uid": uid, "take": { "owner": odd },
                "place": { "branch": "feat", "repo": "proj", "onto": "batch" } }),
    ));
    assert_eq!(facts(&b, &uid).claim, None, "nothing was taken");
    assert!(start(&b, &uid, "host:7", None).unwrap());
}

/// **An agent id with an inner colon is its own spelling.** `jkb task claim --owner agent:cloud:run-3`
/// stores the string verbatim; when `AgentId::parse` rejoined an agent tail with `-`, the same runner
/// re-asserting its claim was refused as non-canonical, and anything built from the parsed owner
/// compared `agent:cloud-run-3` against the stored bytes and matched nothing.
#[test]
fn an_agent_owner_with_a_colon_keeps_its_claim() {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    let uid = add(&b, "colon agent +tasks/x");
    let owner = "agent:cloud:run-3";
    let u = uid.clone();
    db.write_txn("t", move |c, m| {
        let id = jkb_core::task::resolve_ref(c, &u)?.expect("task");
        jkb_core::claim::claim(c, m, id, owner)?;
        Ok(())
    })
    .unwrap();
    assert!(
        start(&b, &uid, owner, None).unwrap(),
        "the holder re-asserts"
    );
    assert_eq!(facts(&b, &uid).claim.as_deref(), Some(owner));
    call(
        &b,
        json!({ "op": "task.release", "uid": uid, "owner": owner }),
    )
    .unwrap();
    assert_eq!(facts(&b, &uid).claim, None, "the release cleared it");
}

/// **A fresh claim by an agent id with an inner colon is stored as sent.** `jkb task start --owner
/// agent:run:7` must write the row the caller named: when `AgentId::parse` rejoined the tail with
/// `-`, the canonical-spelling check refused the owner outright, and a row written from the parsed
/// owner would read `agent:run-7` — which the same owner's re-run then failed to recognize.
#[test]
fn a_fresh_start_by_an_agent_with_a_colon_stores_the_owner_as_sent() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let uid = add(&b, "fresh colon agent +tasks/x");
    let owner = "agent:run:7";
    assert!(start(&b, &uid, owner, None).unwrap(), "the claim is taken");
    assert_eq!(facts(&b, &uid).claim.as_deref(), Some(owner));
    assert!(
        start(&b, &uid, owner, None).unwrap(),
        "the same owner's re-run recognizes its own claim"
    );
    assert_eq!(facts(&b, &uid).claim.as_deref(), Some(owner));
}

/// **A claim held in an older spelling is refused with the way out, not reported as a race.** Its holder,
/// sending the spelling it is now required to, would otherwise pass the lifecycle (which compares parsed
/// owners) and fail the claim's byte compare-and-set.
#[test]
fn a_claim_held_in_an_older_spelling_is_refused_with_the_way_out() {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    let uid = add(&b, "respelled +tasks/x");
    let u = uid.clone();
    db.write_txn("t", move |c, m| {
        let id = jkb_core::task::resolve_ref(c, &u)?.expect("task");
        jkb_core::claim::claim(c, m, id, "host:007")?;
        Ok(())
    })
    .unwrap();
    match call(
        &b,
        json!({ "op": "task.claim", "uid": uid, "owner": "host:7" }),
    )
    .unwrap()
    {
        Response::Claimed { claimed } => {
            assert!(!claimed.acquired);
            let why = claimed.refusal.unwrap();
            assert!(why.contains("--owner 'host:007'"), "{why}");
        }
        other => panic!("{other:?}"),
    }
    call(
        &b,
        json!({ "op": "task.release", "uid": uid, "owner": "host:007" }),
    )
    .unwrap();
    match call(
        &b,
        json!({ "op": "task.claim", "uid": uid, "owner": "host:7" }),
    )
    .unwrap()
    {
        Response::Claimed { claimed } => assert!(claimed.acquired, "{claimed:?}"),
        other => panic!("{other:?}"),
    }
}

fn landing(r: Result<Response, ApiError>) -> Result<super::Landing, ApiError> {
    match r? {
        Response::Landing { landing } => Ok(landing),
        other => panic!("{other:?}"),
    }
}

/// `task.land` finishes a task and frees its claim, labelled with where it landed; a task cancelled
/// meanwhile stays cancelled, and says why; a head that is not a commit is refused.
#[test]
fn a_land_finishes_the_task_unless_it_was_cancelled_meanwhile() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let uid = add(&b, "land it +tasks/x");
    assert!(start(&b, &uid, "host:1", None).unwrap());
    let land = |uid: &str, head: Option<&str>| {
        landing(call(
            &b,
            json!({ "op": "task.land", "uid": uid,
                    "landed": { "branch": "feat", "onto": "batch", "head": head } }),
        ))
    };
    let e = land(&uid, Some("not-a-commit")).unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid);

    let l = land(&uid, Some("abcd1234")).unwrap();
    assert_eq!((l.moved, l.status.as_str()), (true, "done"), "{l:?}");
    assert_eq!(facts(&b, &uid).claim, None);
    match call(&b, json!({ "op": "task.why", "uid": uid })).unwrap() {
        Response::History { entries, .. } => {
            let last = entries.last().unwrap();
            assert_eq!(last.event, "land", "{entries:?}");
            assert_eq!(last.onto.as_deref(), Some("batch"));
        }
        other => panic!("{other:?}"),
    }

    let other = add(&b, "dropped meanwhile +tasks/x");
    assert!(start(&b, &other, "host:1", None).unwrap());
    call(
        &b,
        json!({ "op": "task.set", "uid": other, "status": "cancelled" }),
    )
    .unwrap();
    let l = land(&other, None).unwrap();
    assert!(!l.moved && l.refusal.is_some(), "{l:?}");
    assert_eq!(l.status, "cancelled");
}

/// A landing releases the task's claim **whoever holds it by then**: the claim goes with the terminal
/// status, decided in one place — the lifecycle's plan for every terminal move — and not by a guard in
/// the landing command.
///
/// The case: `jkb task land` removes the session's worktree before it records, so the session owner
/// reads as gone, a `task reclaim` frees the claim and the next SCHEDULER pass claims the task for
/// someone else — all before this op runs. The commits are already on the target, so the task is
/// done; a terminal task holding a claim is a state the claim model forbids, and a worker left holding
/// a landed task would only redo landed work. `settle_landing` once carried an owner-scoped clear meant
/// to spare that claim; it never could, because the status write freed it anyway.
#[test]
fn a_land_releases_a_claim_taken_while_it_ran() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let uid = add(&b, "reclaimed during the gate +tasks/x");
    assert!(start(&b, &uid, "host:1", None).unwrap());
    call(
        &b,
        json!({ "op": "task.release", "uid": uid, "owner": "host:1" }),
    )
    .unwrap();
    claim_for(&b, &uid, "host:7");

    let l = landing(call(
        &b,
        json!({ "op": "task.land", "uid": uid,
                "landed": { "branch": "feat", "onto": "batch", "head": "abcd1234" } }),
    ))
    .unwrap();
    assert_eq!((l.moved, l.status.as_str()), (true, "done"), "{l:?}");
    assert_eq!(facts(&b, &uid).claim, None, "no claim outlives the landing");
}

/// `task.landed` records the queue's graft: it finishes a task in progress, records a landing a guard
/// held back without moving the task, and records nothing for a task the event does not apply to.
#[test]
fn a_queue_landing_is_recorded_as_the_lifecycle_allows() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let landed = |uid: &str| {
        landing(call(
            &b,
            json!({ "op": "task.landed", "uid": uid,
                    "landed": { "branch": "feat", "onto": "batch" } }),
        ))
        .unwrap()
    };
    let events = |uid: &str| match call(&b, json!({ "op": "task.why", "uid": uid })).unwrap() {
        Response::History { entries, .. } => {
            entries.into_iter().map(|e| e.event).collect::<Vec<_>>()
        }
        other => panic!("{other:?}"),
    };

    let working = add(&b, "in flight +tasks/x");
    assert!(start(&b, &working, "host:1", None).unwrap());
    let l = landed(&working);
    assert_eq!((l.moved, l.status.as_str()), (true, "done"), "{l:?}");

    // A parent with an open subtask is held — and the landing is still in its history.
    let parent = add(&b, "parent +tasks/x");
    assert!(start(&b, &parent, "host:1", None).unwrap());
    call(
        &b,
        json!({ "op": "task.add", "text": "child", "managed": true, "under": parent }),
    )
    .unwrap();
    let l = landed(&parent);
    assert!(!l.moved && l.refusal.is_some(), "{l:?}");
    assert_eq!(l.status, "in_progress");
    assert_eq!(
        events(&parent).last().map(String::as_str),
        Some("observed_landed")
    );

    // An open task: the event does not apply, and nothing is written.
    let open = add(&b, "never started +tasks/x");
    let before = events(&open);
    let l = landed(&open);
    assert!(!l.moved, "{l:?}");
    assert_eq!(events(&open), before, "nothing recorded");
}

/// `recorded` is the daemon's own record of a landing it admitted on a check run: a caller of
/// `task.landed` may not state it, and the check run is not a field a caller can send.
#[test]
fn a_queue_landing_may_not_claim_the_recorded_tier() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let uid = add(&b, "in flight +tasks/x");
    assert!(start(&b, &uid, "host:1", None).unwrap());
    let e = landing(call(
        &b,
        json!({ "op": "task.landed", "uid": uid,
                "landed": { "branch": "feat", "onto": "batch", "gate": "recorded" } }),
    ))
    .expect_err("a recorded tier from a caller");
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(e.message.contains("recorded by jkb's land runner"), "{e:?}");
    let forged = json!({ "op": "task.landed", "uid": uid,
        "landed": { "branch": "feat", "onto": "batch", "gate": "fast", "check_run": 7 } });
    assert!(
        serde_json::from_value::<crate::Request>(forged).is_err(),
        "a check run is not a caller's field"
    );
    let l = landing(call(
        &b,
        json!({ "op": "task.landed", "uid": uid,
                "landed": { "branch": "feat", "onto": "batch", "gate": "fast" } }),
    ))
    .unwrap();
    assert!(l.moved, "{l:?}");
}

/// `task.review_findings` counts every finding, and the open must-fix ones apart, across every named
/// review; a finished or lower-priority finding does not block.
#[test]
fn review_findings_count_what_blocks_a_landing() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    add(&b, "must fix !p1 +reviews/one");
    add(&b, "must fix too !p0 +reviews/two");
    add(&b, "a concern !p2 +reviews/one");
    let done = add(&b, "fixed !p1 +reviews/two");
    call(
        &b,
        json!({ "op": "task.set", "uid": done, "status": "done" }),
    )
    .unwrap();
    let ask = |nss: serde_json::Value| match call(
        &b,
        json!({ "op": "task.review_findings", "namespaces": nss }),
    ) {
        Ok(Response::ReviewFindings { findings }) => Ok(findings),
        Ok(other) => panic!("{other:?}"),
        Err(e) => Err(e),
    };
    let f = ask(json!(["reviews/one", "reviews/two"])).unwrap();
    assert_eq!(
        (f.total, f.open_count, f.open_must_fix.len()),
        (4, 2, 2),
        "{f:?}"
    );
    let f = ask(json!(["reviews/nowhere"])).unwrap();
    assert_eq!((f.total, f.open_count), (0, 0));
    let many: Vec<String> = (0..=super::MAX_REVIEW_NAMESPACES)
        .map(|i| format!("r/{i}"))
        .collect();
    assert_eq!(ask(json!(many)).unwrap_err().code, ErrorCode::Invalid);
}

/// A finding's title is cut to its cap, and a namespace set holding more tasks than a review can is
/// refused with the remedy.
#[test]
fn review_findings_are_bounded() {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    let long = "x".repeat(super::MAX_FINDING_TITLE_CHARS + 50);
    // A title from before the limit, or imported from a file: still shown cut.
    db.write_txn("t", move |c, m| {
        let mut t = jkb_core::task::NewTask::new(
            "task:long",
            long.as_str(),
            jkb_core::task::Under::inbox_of("t"),
        );
        "reviews/long".clone_into(&mut t.home);
        t.priority = Some(1);
        t.title_source = jkb_core::task::TitleSource::Existing;
        jkb_core::task::create(c, m, &t).map(|_| ())
    })
    .unwrap();
    let ask = |nss: serde_json::Value| {
        call(
            &b,
            json!({ "op": "task.review_findings", "namespaces": nss }),
        )
    };
    match ask(json!(["reviews/long"])).unwrap() {
        Response::ReviewFindings { findings } => assert_eq!(
            findings.open_must_fix[0].title.chars().count(),
            super::MAX_FINDING_TITLE_CHARS
        ),
        other => panic!("{other:?}"),
    }
    db.write_txn("t", |c, m| {
        for i in 0..=super::MAX_EXAMINED_FINDINGS {
            let mut t = jkb_core::task::NewTask::new(
                format!("task:huge-{i}"),
                format!("t{i}"),
                jkb_core::task::Under::inbox_of("t"),
            );
            "reviews/huge".clone_into(&mut t.home);
            jkb_core::task::create(c, m, &t)?;
        }
        Ok(())
    })
    .unwrap();
    let e = ask(json!(["reviews/huge"])).unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid);
    assert!(e.message.contains("--no-review"), "{e:?}");
    assert!(
        !e.message.contains("tag rm"),
        "a tag no longer records a round, so removing one is no remedy: {e:?}"
    );
}

/// `task.staging` answers only the repo's tasks that have somewhere to land, with what a row needs.
#[test]
fn the_staging_read_lists_the_repo_s_landing_tasks() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let landing = add(&b, "landing work");
    let parent_sub = add(&b, "a sub");
    let elsewhere = add(&b, "other repo");
    let _idle = add(&b, "never started");
    assert!(start_on(&b, &landing, "host:1", None, "feat", "batch").unwrap());
    call(
        &b,
        json!({ "op": "task.add", "text": "child", "under": landing, "managed": true }),
    )
    .unwrap();
    assert!(start_on(&b, &parent_sub, "host:1", None, "f2", "batch").unwrap());
    call(
        &b,
        json!({ "op": "task.start", "uid": elsewhere, "take": { "owner": "host:1" },
                "place": { "branch": "x", "repo": "other", "onto": "batch" } }),
    )
    .unwrap();
    let Response::StagingTasks { tasks, truncated } = call(
        &b,
        json!({ "op": "task.staging", "repo": "proj", "all": true }),
    )
    .unwrap() else {
        panic!("staging")
    };
    assert!(!truncated);
    let rows: Vec<(&str, &str, &str, bool)> = tasks
        .iter()
        .map(|t| {
            (
                t.uid.as_str(),
                t.title.as_str(),
                t.land_target.as_str(),
                t.open_subtasks,
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            (landing.as_str(), "landing work", "batch", true),
            (parent_sub.as_str(), "a sub", "batch", false),
        ]
    );
    assert_eq!(tasks[0].tags["branch"], vec!["feat".to_owned()]);
    assert_eq!(tasks[0].status, "in_progress");
    let e = call(&b, json!({ "op": "task.staging", "repo": "" })).unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid);

    // A spent batch — every task on it finished — is left out unless asked for.
    let old = add(&b, "shipped long ago");
    assert!(start_on(&b, &old, "host:1", None, "f3", "old-batch").unwrap());
    call(
        &b,
        json!({ "op": "task.set", "uid": old, "status": "done" }),
    )
    .unwrap();
    let targets = |all: bool| match call(
        &b,
        json!({ "op": "task.staging", "repo": "proj", "all": all }),
    )
    .unwrap()
    {
        Response::StagingTasks { tasks, .. } => tasks
            .into_iter()
            .map(|t| t.land_target)
            .collect::<std::collections::BTreeSet<_>>(),
        other => panic!("{other:?}"),
    };
    assert!(!targets(false).contains("old-batch"));
    assert!(targets(true).contains("old-batch"));
    assert!(targets(false).contains("batch"), "a live batch is listed");
}

fn why(b: &LocalBackend, uid: &str) -> Vec<crate::tasks::HistoryEntry> {
    match call(b, json!({ "op": "task.why", "uid": uid })).unwrap() {
        Response::History { entries, .. } => entries,
        other => panic!("{other:?}"),
    }
}

/// One `task.start` is one entry in the task's history: the `start` row carries the branch and land
/// target, so no `note` repeats them. A `note` is still the record when no transition row was written
/// — a kept claim — since then nothing else carries where the work now is.
#[test]
fn a_start_is_one_entry_in_the_history() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let uid = add(&b, "one action, one row +tasks/x");
    assert!(start_on(&b, &uid, "host:1", None, "feat", "batch").unwrap());
    let rows = why(&b, &uid);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(
        (
            row.event.as_str(),
            row.from.as_deref(),
            row.to.as_str(),
            row.agent.as_deref(),
            row.branch.as_deref(),
            row.onto.as_deref(),
        ),
        (
            "start",
            Some("open"),
            "in_progress",
            Some("host:1"),
            Some("feat"),
            Some("batch")
        ),
        "{rows:?}"
    );

    // The same owner starting it again somewhere else: the declared `in_progress` self-loop, so
    // again one `start` row carrying the new place, and no note beside it.
    assert!(start_on(&b, &uid, "host:1", None, "feat2", "batch2").unwrap());
    let rows = why(&b, &uid);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(
        (
            rows[1].event.as_str(),
            rows[1].agent.as_deref(),
            rows[1].branch.as_deref(),
            rows[1].onto.as_deref()
        ),
        ("start", Some("host:1"), Some("feat2"), Some("batch2")),
        "{rows:?}"
    );

    // A kept claim produces no transition, so the note is its only record.
    assert!(call(
        &b,
        json!({ "op": "task.start", "uid": uid, "keep": "host:1",
                "place": { "branch": "feat3", "repo": "proj", "onto": "batch3" } }),
    )
    .map(taken)
    .unwrap());
    let rows = why(&b, &uid);
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(
        (rows[2].event.as_str(), rows[2].branch.as_deref()),
        ("note", Some("feat3")),
        "{rows:?}"
    );
}

/// `task.facts`' `start_refusal` is the machine's refusal from the task's state and nothing else: for
/// every status, `Some` exactly when the lifecycle has no `start` edge out of it, and `None` for a
/// task somebody else holds — the guard's refusal depends on who asks, which only the write knows.
#[test]
fn the_start_refusal_is_the_machines_verdict_on_the_state() {
    use jkb_core::lifecycle::{self, TaskEvent, TaskFacts};
    use jkb_types::TaskStatus;

    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    for status in [
        TaskStatus::Open,
        TaskStatus::InProgress,
        TaskStatus::NeedsReview,
        TaskStatus::Done,
        TaskStatus::Cancelled,
    ] {
        let uid = add(&b, &format!("in {} +tasks/x", status.as_str()));
        if status != TaskStatus::Open {
            call(
                &b,
                json!({ "op": "task.set", "uid": uid, "status": status.as_str() }),
            )
            .unwrap();
        }
        let f = facts(&b, &uid);
        assert_eq!(f.status, status.as_str());
        let undefined = matches!(
            lifecycle::apply(
                &TaskFacts {
                    status,
                    ..TaskFacts::default()
                },
                TaskEvent::Start
            ),
            jkb_fsm::Outcome::Undefined { .. }
        );
        assert_eq!(f.start_refusal.is_some(), undefined, "{status:?}: {f:?}");
    }

    let held = add(&b, "held by another +tasks/x");
    assert!(start(&b, &held, "host:1", None).unwrap());
    assert_eq!(
        facts(&b, &held).start_refusal,
        None,
        "another owner's claim is the guard's to judge at the write"
    );
}

/// A take never frees a Claude session's claim on the caller's word: displacing it needs the
/// registry to show that session ended — while it runs, or while nothing is known of it, the take is
/// refused and the claim stays.
#[test]
fn a_take_displaces_a_claude_session_s_claim_only_once_the_registry_shows_it_ended() {
    use jkb_core::claude_session::{ended, started, Process};
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    let uid = add(&b, "held by a session");
    let holder = "claude-session:s-a";
    assert!(start(&b, &uid, holder, None).unwrap());
    let p = || Process {
        session: "s-a",
        pid: "7",
        instance: "h",
    };
    for (live, why) in [(false, "unknown"), (true, "live")] {
        if live {
            db.write_txn("t", move |c, m| {
                started(c, m, &p(), "/w", "startup", 1).map(|_| ())
            })
            .unwrap();
        }
        let e = start(&b, &uid, "box:9", Some(holder)).unwrap_err();
        assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
        assert!(e.message.contains(why), "{e:?}");
        assert_eq!(facts(&b, &uid).claim.as_deref(), Some(holder));
    }
    // Its own re-take is not a displacement.
    assert!(start(&b, &uid, holder, Some(holder)).unwrap());
    db.write_txn("t", move |c, m| ended(c, m, &p(), "other", 2).map(|_| ()))
        .unwrap();
    assert!(start(&b, &uid, "box:9", Some(holder)).unwrap());
    assert_eq!(facts(&b, &uid).claim.as_deref(), Some("box:9"));
}

/// An ordinary landing serializes exactly as it did before a landing could state its switches, so an
/// older daemon still reads it; a switch it names is carried, and one it does not know is refused.
#[test]
fn a_landing_states_only_the_switches_it_was_run_with() {
    let plain = super::Landed::new("b", "o", None);
    assert_eq!(
        serde_json::to_value(&plain).unwrap(),
        json!({ "branch": "b", "onto": "o", "head": null })
    );
    let gated = super::Landed {
        bypass: super::LandBypass {
            inline_gate: true,
            ..super::LandBypass::default()
        },
        ..plain.clone()
    };
    assert_eq!(
        serde_json::to_value(&gated).unwrap()["bypass"],
        json!({ "inline_gate": true })
    );
    let back: super::Landed =
        serde_json::from_value(serde_json::to_value(&gated).unwrap()).unwrap();
    assert_eq!(back, gated);
    assert_eq!(gated.bypass.names(), ["--gate"]);
    assert!(plain.bypass.is_none());
    assert!(serde_json::from_value::<super::Landed>(json!({
        "branch": "b", "onto": "o", "bypass": { "no_lease": true }
    }))
    .is_err());
    // Finding no gate is stated, though it is no flag; and the repository landed in is carried.
    let ungated = super::LandBypass {
        no_gate_found: true,
        ..super::LandBypass::default()
    };
    assert!(!ungated.is_none());
    assert!(ungated.names().is_empty());
    let here = super::Landed {
        repo: Some("r".into()),
        bypass: ungated,
        ..plain
    };
    assert_eq!(
        serde_json::to_value(&here).unwrap(),
        json!({ "branch": "b", "onto": "o", "head": null, "repo": "r",
                "bypass": { "no_gate_found": true } })
    );
}

/// Tag `uid` with `facet=value`, adding to what it carries.
fn tag(b: &LocalBackend, uid: &str, facet_value: &str) {
    call(
        b,
        json!({ "op": "task.tag", "uid": uid, "facet_value": facet_value, "mode": "add" }),
    )
    .unwrap();
}

/// A lead tagged with its own uid, as the swarm tags it, and `n` open members naming it.
fn group(b: &LocalBackend, n: usize) -> (String, Vec<String>) {
    let lead = add(b, "the lead +tasks/x");
    tag(b, &lead, &format!("swarm-lead={lead}"));
    let members = (0..n)
        .map(|i| {
            let m = add(b, &format!("member {i} +tasks/x"));
            tag(b, &m, &format!("swarm-lead={lead}"));
            m
        })
        .collect();
    (lead, members)
}

/// Everything a start writes on a task: status, claim, tags, land target and history length.
type Written = (
    String,
    Option<String>,
    std::collections::BTreeMap<String, Vec<String>>,
    Option<String>,
    usize,
);

/// [`Written`] for `uid`, to compare before and after a refused start.
fn written(b: &LocalBackend, uid: &str) -> Written {
    let f = facts(b, uid);
    (f.status, f.claim, f.tags, f.land_target, why(b, uid).len())
}

/// **Starting a lead starts its group.** Every open member is claimed by the lead's owner, carries
/// the lead's branch, repo and land target, and has one `start` row with them — as if started by hand.
#[test]
fn starting_a_lead_starts_its_group() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let (lead, members) = group(&b, 2);
    // Another group's task is not this one's.
    let other = add(&b, "another group +tasks/x");
    tag(&b, &other, "swarm-lead=task:someone-else");

    assert!(start_on(&b, &lead, "host:1", None, "feat", "batch").unwrap());
    for uid in std::iter::once(&lead).chain(&members) {
        let f = facts(&b, uid);
        assert_eq!(f.status, "in_progress", "{uid}");
        assert_eq!(f.claim.as_deref(), Some("host:1"), "{uid}");
        assert_eq!(f.tags["branch"], ["feat"], "{uid}");
        assert_eq!(f.tags["repo"], ["proj"], "{uid}");
        assert_eq!(f.land_target.as_deref(), Some("batch"), "{uid}");
        let rows = why(&b, uid);
        assert_eq!(rows.len(), 1, "{uid}: {rows:?}");
        assert_eq!(
            (
                rows[0].event.as_str(),
                rows[0].agent.as_deref(),
                rows[0].branch.as_deref(),
                rows[0].onto.as_deref()
            ),
            ("start", Some("host:1"), Some("feat"), Some("batch")),
            "{uid}: {rows:?}"
        );
    }
    let o = facts(&b, &other);
    assert_eq!((o.status.as_str(), o.claim), ("open", None));

    // A re-start of the lead re-starts the group exactly as a re-start by hand does: the same
    // owner's `in_progress` self-loop, one more row each, at the new place.
    assert!(start_on(&b, &lead, "host:1", None, "feat", "batch2").unwrap());
    for uid in std::iter::once(&lead).chain(&members) {
        assert_eq!(why(&b, uid).len(), 2, "{uid}");
        assert_eq!(facts(&b, uid).land_target.as_deref(), Some("batch2"));
    }
}

/// The implementer's path: the coordinator claimed the lead, and the implementer starts it keeping
/// that claim. The members end claimed by the kept owner, each with its place recorded.
#[test]
fn starting_a_lead_keeps_the_kept_owner_for_its_group() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let (lead, members) = group(&b, 2);
    claim_for(&b, &lead, "coord:1");
    // One member the coordinator already claimed, one it did not.
    claim_for(&b, &members[0], "coord:1");
    assert!(call(
        &b,
        json!({ "op": "task.start", "uid": lead, "keep": "coord:1",
                "place": { "branch": "feat", "repo": "proj", "onto": "batch" } }),
    )
    .map(taken)
    .unwrap());
    for uid in &members {
        let f = facts(&b, uid);
        assert_eq!(
            (f.status.as_str(), f.claim.as_deref()),
            ("in_progress", Some("coord:1")),
            "{uid}"
        );
        assert_eq!(f.tags["branch"], ["feat"], "{uid}");
        assert_eq!(f.land_target.as_deref(), Some("batch"), "{uid}");
    }
}

/// **All or nothing.** A member some other owner holds refuses the whole start, naming the member
/// and its holder, and nothing is written: not on the lead, not on any member.
#[test]
fn a_member_held_elsewhere_refuses_the_whole_start() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let (lead, members) = group(&b, 3);
    claim_for(&b, &members[1], "host:9");
    let all: Vec<&String> = std::iter::once(&lead).chain(&members).collect();
    let before: Vec<_> = all.iter().map(|u| written(&b, u)).collect();

    let e = start_on(&b, &lead, "host:1", None, "feat", "batch").unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(e.message.contains(members[1].as_str()), "{e:?}");
    assert!(e.message.contains("host:9"), "{e:?}");
    assert!(e.message.contains("nothing was changed"), "{e:?}");
    let after: Vec<_> = all.iter().map(|u| written(&b, u)).collect();
    assert_eq!(before, after, "a refused group start writes nothing");
}

/// A member naming two leads is a contradiction, and refuses the start with nothing written.
#[test]
fn a_member_with_two_leads_refuses_the_start() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let (lead, members) = group(&b, 1);
    tag(&b, &members[0], "swarm-lead=task:another-lead");
    let before = (written(&b, &lead), written(&b, &members[0]));
    let e = start_on(&b, &lead, "host:1", None, "feat", "batch").unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(e.message.contains(members[0].as_str()), "{e:?}");
    assert_eq!(before, (written(&b, &lead), written(&b, &members[0])));
}

/// A finished member is left finished: a cancelled task keeps its facets, and starting it would
/// revive it.
#[test]
fn a_finished_member_is_left_alone() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    let (lead, members) = group(&b, 2);
    call(
        &b,
        json!({ "op": "task.set", "uid": members[0], "status": "cancelled" }),
    )
    .unwrap();
    let before = written(&b, &members[0]);
    assert!(start_on(&b, &lead, "host:1", None, "feat", "batch").unwrap());
    assert_eq!(written(&b, &members[0]), before);
    assert_eq!(facts(&b, &members[1]).status, "in_progress");
}

/// `task.start` through a file-rooted client refuses a member filed outside its roots with the
/// whole start, as it would refuse the lead itself.
#[test]
fn a_member_a_rooted_client_may_not_write_refuses_the_start() {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    let (lead, members) = group(&b, 1);
    let member = members[0].clone();
    let uri = format!(
        "file:///Users/u/Documents/out/tasks.md#{}",
        member.trim_start_matches("task:")
    );
    db.write_txn("t", move |c, m| {
        let id = jkb_core::item::id_for_uid(c, &member)?.expect("the member");
        jkb_core::binding::set(
            c,
            m,
            id,
            &uri,
            Some(jkb_types::SyncMode::Bidirectional),
            None,
        )
    })
    .unwrap();
    let rooted = crate::tests::rooted(&db);
    let before = (written(&b, &lead), written(&b, &members[0]));
    let e = start_on(&rooted, &lead, "host:1", None, "feat", "batch").unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(e.message.contains(members[0].as_str()), "{e:?}");
    assert!(e.message.contains("Documents/out"), "{e:?}");
    assert_eq!(before, (written(&b, &lead), written(&b, &members[0])));
}
