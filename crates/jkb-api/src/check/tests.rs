use std::path::{Path, PathBuf};
use std::sync::Arc;

use jkb_core::Db;
use jkb_types::check::RecorderRole;
use serde_json::{json, Value};

use crate::rbac::{Caller, OpPermission, Tickets, CHECK_RECORD_PREFIX, OP_GRANTS};
use crate::{ApiError, Backend, ErrorCode, LocalBackend, Request, Response};

const COMMIT: &str = "1111111111111111111111111111111111111111";
const TREE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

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
        let container = match call(&op, json!({ "op": "role.rotate_container" })).unwrap() {
            Response::Granted { token, .. } => token,
            other => panic!("{other:?}"),
        };
        for (agent_type, role) in [
            ("implementer", "implementer"),
            ("reviewer", "reviewer"),
            ("designer", "designer"),
            ("systemic", "systemic_reviewer"),
        ] {
            call(
                &op,
                json!({ "op": "role.map", "agent_type": agent_type, "role": role }),
            )
            .unwrap();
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

    /// A ticket for a subagent of `agent_type`, as the harness's hook mints one per tool call.
    fn ticket(&self, agent_type: &str, agent_id: &str) -> LocalBackend {
        let token = match call(
            &self.as_token(&self.container),
            json!({ "op": "attest.mint", "session": "s", "agent_id": agent_id,
                    "agent_type": agent_type, "tool_use_id": format!("t-{agent_id}") }),
        )
        .unwrap()
        {
            Response::Ticket { token } => token,
            other => panic!("{other:?}"),
        };
        self.as_token(&token)
    }

    /// A grant token of `role`.
    fn grant(&self, role: &str, task: Option<&str>) -> LocalBackend {
        match call(
            &self.op,
            json!({ "op": "role.grant", "role": role, "task": task, "agent": format!("{role}-1") }),
        )
        .unwrap()
        {
            Response::Granted { token, .. } => self.as_token(&token),
            other => panic!("{other:?}"),
        }
    }

    fn task(&self, text: &str) -> String {
        match call(&self.op, json!({ "op": "task.add", "text": text })).unwrap() {
            Response::Added { added } => added.uid,
            other => panic!("{other:?}"),
        }
    }
}

fn call(b: &LocalBackend, r: Value) -> Result<Response, ApiError> {
    b.call(serde_json::from_value(crate::test_repo::in_repo(b, r)).expect("request parses"))
}

fn local(task: Option<&str>) -> Value {
    json!({ "op": "check.record", "repo": "t", "source": "local", "command": "true",
            "commit_sha": COMMIT, "tree": TREE, "clean": true, "outcome": "pass",
            "exit_code": 0, "duration_ms": 5, "task": task,
            "started_at": "2026-12-20T09:33:29.789Z" })
}

fn ci(url: &str) -> Value {
    json!({ "op": "check.record", "repo": "t", "source": "ci", "command": "ci/test",
            "commit_sha": COMMIT, "clean": true, "outcome": "fail", "url": url,
            "forge": "github", "run_id": 7, "started_at": "2026-12-20T09:33:29.789Z" })
}

#[allow(clippy::needless_pass_by_value)] // every call site builds its request inline
fn recorded(b: &LocalBackend, r: Value) -> i64 {
    match call(b, r.clone()).unwrap_or_else(|e| panic!("{r}: {e:?}")) {
        Response::CheckRecorded { id } => id,
        other => panic!("{other:?}"),
    }
}

#[allow(clippy::needless_pass_by_value)] // every call site builds its request inline
fn refused(b: &LocalBackend, r: Value) -> ApiError {
    let e = call(b, r.clone()).expect_err(&r.to_string());
    assert_eq!(e.code, ErrorCode::Forbidden, "{r}: {e:?}");
    e
}

fn role_of(kb: &Kb, id: i64) -> (String, RecorderRole) {
    kb.db
        .read(move |c| {
            let run = jkb_core::check_run::get(c, id)?.unwrap();
            Ok((run.recorder, run.recorder_role))
        })
        .unwrap()
}

/// The writer table, row by row: an implementer and a reviewer record local rows for exactly their
/// own task; a coordinator records local rows and no CI; a designer and a systemic reviewer record
/// nothing; only the operator records CI rows and waives.
#[test]
fn who_may_record_which_rows() {
    let kb = Kb::new();
    let a = kb.task("task a");
    let b = kb.task("task b");
    let sub = match call(
        &kb.op,
        json!({ "op": "task.add", "text": "sub of a", "under": a }),
    )
    .unwrap()
    {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };

    // An implementer ticket: none named is refused; naming `a` binds it and records; then `b`, and
    // even `a`'s subtask, are refused — a run is recorded for the task itself.
    let imp = kb.ticket("implementer", "i1");
    refused(&imp, local(None));
    let id = recorded(&imp, local(Some(&a)));
    assert_eq!(
        role_of(&kb, id),
        ("implementer@i1".into(), RecorderRole::Implementer)
    );
    refused(&imp, local(Some(&b)));
    let e = refused(&imp, local(Some(&sub)));
    assert!(e.message.contains("that task itself"), "{e:?}");
    refused(&imp, ci("https://ci/imp"));

    // A reviewer, the same.
    let rev = kb.ticket("reviewer", "r1");
    refused(&rev, local(None));
    let id = recorded(&rev, local(Some(&a)));
    assert_eq!(role_of(&kb, id).1, RecorderRole::Reviewer);
    refused(&rev, local(Some(&b)));
    refused(&rev, ci("https://ci/rev"));

    // A coordinator records local rows, with a task or without, and no CI.
    let coord = kb.grant("coordinator", None);
    let id = recorded(&coord, local(None));
    assert_eq!(role_of(&kb, id).1, RecorderRole::Coordinator);
    recorded(&coord, local(Some(&b)));
    let e = refused(&coord, ci("https://ci/coord"));
    assert!(e.message.contains("operator"), "{e:?}");

    // A designer and a systemic reviewer record nothing.
    refused(&kb.ticket("designer", "d1"), local(Some(&a)));
    refused(&kb.ticket("systemic", "s1"), local(Some(&b)));

    // Only the operator records CI rows and waives them.
    let ci_id = recorded(&kb.op, ci("https://ci/1"));
    assert_eq!(
        role_of(&kb, ci_id),
        ("operator".into(), RecorderRole::Operator)
    );
    for who in [&imp, &rev, &coord] {
        refused(who, json!({ "op": "check.waive", "id": ci_id }));
    }
    match call(&kb.op, json!({ "op": "check.waive", "id": ci_id })).unwrap() {
        Response::CheckWaived { run } => assert_eq!(run.waived_by.as_deref(), Some("operator")),
        other => panic!("{other:?}"),
    }
    // Reads are everyone's.
    for who in [&imp, &rev, &coord, &kb.ticket("designer", "d2")] {
        match call(
            who,
            json!({ "op": "check.show", "repo": "t", "commit": COMMIT }),
        )
        .unwrap()
        {
            Response::CheckRuns { runs, .. } => assert!(runs.len() >= 5),
            other => panic!("{other:?}"),
        }
        match call(
            who,
            json!({ "op": "check.reuse", "repo": "t", "tree": TREE, "command": "true" }),
        )
        .unwrap()
        {
            Response::CheckReuse { reuse } => {
                assert!(matches!(reuse, jkb_types::check::Reuse::Reusable { .. }));
            }
            other => panic!("{other:?}"),
        }
    }
}

/// A body naming its own recorder is refused, never believed: the daemon sets who recorded it.
#[test]
fn a_request_cannot_name_its_recorder() {
    for field in [
        "recorder",
        "recorder_role",
        "recorded_at",
        "waived_by",
        "id",
    ] {
        let mut r = local(None);
        r[field] = json!("operator");
        assert!(
            serde_json::from_value::<Request>(r).is_err(),
            "{field} is refused"
        );
    }
}

/// `check_run::TRUSTED_LOCAL` is exactly the set of recorder roles that can write a local row: each
/// role RBAC lets record (by [`OpPermission::CheckRecord`]), and the land runner the daemon writes
/// for. A role added to either without the other fails here.
#[test]
fn trusted_local_is_the_set_rbac_lets_write_local_rows() {
    use jkb_rbac::Grants as _;
    let mut writers: Vec<RecorderRole> = <jkb_core::roles::Role as jkb_rbac::Role>::ALL
        .iter()
        .filter(|r| OP_GRANTS.permits(**r, OpPermission::CheckRecord))
        .map(|r| {
            crate::check::recorder_role(&crate::rbac::Principal {
                roles: vec![*r],
                scope: None,
                label: "x".into(),
                kind: crate::rbac::PrincipalKind::Operator,
            })
            .unwrap()
        })
        .collect();
    writers.push(RecorderRole::LandRunner);
    writers.sort_by_key(|r| r.as_str());
    let mut trusted = jkb_core::check_run::TRUSTED_LOCAL.to_vec();
    trusted.sort_by_key(|r| r.as_str());
    assert_eq!(writers, trusted);
}

/// A local row decides exactly one thing on a landing path: a `recorded` landing (the operator's
/// ruling of 2027-01-01, which retired "a local row is advisory"). Pinned here: the one read of the
/// record on a landing path is [`jkb_core::check_run::landing_pass`] and its refusal,
/// `no_landing_pass`, both called from `crates/jkb-api/src/land.rs`, whose qualifying clauses are
/// that module's and are tested there. Every other file on a landing path names no read of the
/// record (its core module, its table, its read ops or its row type): the landing carries only the
/// chosen run's id and base, as `check_run`, a field. Every check-run read goes through
/// `jkb_core::check_run`, because only that module (and its migrations) names the table. CI's
/// verdict on a staging branch reaches a landing path only through `jkb_core::staging`, which reads
/// CI rows alone (a local row never reddens or verifies a branch, pinned there by
/// `a_local_check_run_on_a_post_neither_reddens_nor_verifies`).
#[test]
fn no_landing_path_reads_a_check_run() {
    let root = crate::manifest_dir().join("../..");
    let landing = [
        "crates/jkb-land",
        "crates/jkb-land-host",
        "crates/jkb-land-trust",
        "crates/jkb-api/src/land.rs",
        "crates/jkb-api/src/land",
        "crates/jkb-api/src/review_gate.rs",
        "crates/jkb-api/src/sessions.rs",
        "crates/jkb-core/src/exec/land.rs",
        "crates/jkb-core/src/exec/land",
        "crates/jkb-core/src/reviews.rs",
        "crates/jkb-cli/src/land_cli.rs",
        "crates/jkb-cli/src/session.rs",
        "crates/jkb-cli/src/staging.rs",
        "crates/jkb-cli/src/exec_cli/land_runner.rs",
        "crates/jkb-cli/src/exec_cli/land_runner",
        "scripts/merge-queue.sh",
    ];
    let names = ["check_runs", "CheckShow", "CheckReuse", "CheckRun"];
    let phrases = [
        "check.show",
        "check.reuse",
        "check show",
        "check reuse",
        "check_run::",
    ];
    // The one landing-path read, and the only file allowed it.
    let reads = [
        "jkb_core::check_run::landing_pass(",
        "jkb_core::check_run::no_landing_pass(",
    ];
    let reader = root.join("crates/jkb-api/src/land.rs");
    let mut read_seen = [false; 2];
    let mut files = Vec::new();
    for p in landing {
        let path = root.join(p);
        assert!(
            path.exists(),
            "{p} is gone: update this list to where landing lives now"
        );
        walk(&path, &mut files);
    }
    for f in &files {
        let mut text = std::fs::read_to_string(f).unwrap_or_default();
        if *f == reader {
            for (i, r) in reads.iter().enumerate() {
                read_seen[i] = text.contains(r);
                text = text.replace(r, "");
            }
            // Its doc links name the read, with no call.
            text = text.replace("jkb_core::check_run::landing_pass`", "`");
        }
        let tokens: Vec<&str> = text
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .collect();
        for n in names {
            assert!(!tokens.contains(&n), "{} names `{n}`", f.display());
        }
        for p in phrases {
            assert!(!text.contains(p), "{} names `{p}`", f.display());
        }
    }
    assert_eq!(
        read_seen,
        [true, true],
        "land.rs no longer makes the one landing-path read of a check run: update this test"
    );
    // And the table is named only by its module and its migration.
    let mut all = Vec::new();
    walk(&root.join("crates"), &mut all);
    walk(&root.join("scripts"), &mut all);
    for f in &all {
        let rel = f
            .strip_prefix(&root)
            .unwrap_or(f)
            .to_string_lossy()
            .into_owned();
        if rel.starts_with("crates/jkb-core/src/check_run")
            || rel.ends_with("V045__check_runs.sql")
            || rel.ends_with("V063__ci_runs.sql")
            || rel.ends_with("V065__check_run_allocation.sql")
            || rel.starts_with("crates/jkb-core/src/changelog.rs")
            || rel.starts_with("crates/jkb-api/src/check/tests.rs")
        {
            continue;
        }
        let text = std::fs::read_to_string(f).unwrap_or_default();
        for sql in ["FROM check_runs", "JOIN check_runs", "UPDATE check_runs"] {
            assert!(
                !text.contains(sql),
                "{rel} reads the table directly: `{sql}`"
            );
        }
    }
}

fn walk(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_file() {
        if path
            .extension()
            .is_some_and(|e| e == "rs" || e == "sh" || e == "sql")
        {
            out.push(path.to_path_buf());
        }
        return;
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.file_name()
            .is_some_and(|n| n == "target" || n == "node_modules")
        {
            continue;
        }
        walk(&p, out);
    }
}

// ---- `check.begin` / `check.finish`: a run outlives the ticket it began under ----

/// A start `ago_ms` before now: an allocated row's key lives a day from its start.
fn started(ago_ms: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    jkb_types::check::utc_timestamp(u64::try_from(now).unwrap() - ago_ms)
}

/// The start every begun run below shares.
static STARTED: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| started(1000));

/// `check.begin`'s body for a run of `command` for `task`.
fn head(task: Option<&str>) -> Value {
    json!({ "op": "check.begin", "repo": "t", "command": "./check --fast", "cwd": "sub",
            "commit_sha": COMMIT, "tree": TREE, "base": COMMIT, "task": task,
            "started_at": *STARTED, "clean_before": true })
}

/// How many rows are allocated and unfilled.
fn unfinished(kb: &Kb) -> usize {
    match call(
        &kb.op,
        json!({ "op": "check.show", "repo": "t", "commit": COMMIT }),
    )
    .unwrap()
    {
        Response::CheckRuns { unfinished, .. } => unfinished.len(),
        other => panic!("{other:?}"),
    }
}

fn tail() -> Value {
    json!({ "op": "check.finish", "outcome": "pass", "exit_code": 0, "duration_ms": 200_000,
            "clean_after": true })
}

impl Kb {
    /// A ticket's token, minted for tool call `tool` of `agent_id` (a subagent of `agent_type`), or
    /// of the main session when `agent_id` is `None`.
    fn ticket_token(&self, agent: Option<(&str, &str)>, tool: &str) -> String {
        let mut ask = json!({ "op": "attest.mint", "session": "s", "tool_use_id": tool });
        if let Some((agent_type, agent_id)) = agent {
            ask["agent_type"] = json!(agent_type);
            ask["agent_id"] = json!(agent_id);
        }
        match call(&self.as_token(&self.container), ask).unwrap() {
            Response::Ticket { token } => token,
            other => panic!("{other:?}"),
        }
    }
}

#[allow(clippy::needless_pass_by_value)] // every call site builds its request inline
fn begun(b: &LocalBackend, r: Value) -> String {
    match call(b, r.clone()).unwrap_or_else(|e| panic!("{r}: {e:?}")) {
        Response::CheckBegun { token } => {
            assert!(token.starts_with(CHECK_RECORD_PREFIX), "{token}");
            token
        }
        other => panic!("{other:?}"),
    }
}

fn run_of(kb: &Kb, id: i64) -> jkb_types::check::CheckRun {
    kb.db
        .read(move |c| Ok(jkb_core::check_run::get(c, id)?.unwrap()))
        .unwrap()
}

fn rows(kb: &Kb) -> usize {
    match call(
        &kb.op,
        json!({ "op": "check.show", "repo": "t", "commit": COMMIT }),
    )
    .unwrap()
    {
        Response::CheckRuns { runs, .. } => runs.len(),
        other => panic!("{other:?}"),
    }
}

/// The failure this pins: the begin's ticket is released (the harness moved the call to the
/// background, and `PostToolUse` fired) before the run ends — and the run still records, as the
/// ticket's principal, with the begin's head. The same credential then finishes nothing more.
#[test]
fn a_run_begun_under_a_ticket_records_after_the_ticket_is_released() {
    let kb = Kb::new();
    let a = kb.task("task a");
    let ticket = kb.ticket_token(Some(("implementer", "i1")), "tool-1");
    let token = begun(&kb.as_token(&ticket), head(Some(&a)));

    assert_eq!(kb.tickets.release("s", None, Some("tool-1")).unwrap(), 1);
    let gone = call(&kb.as_token(&ticket), json!({ "op": "role.whoami" })).unwrap_err();
    assert_eq!(gone.code, ErrorCode::Unauthorized, "the ticket is dead");

    let id = recorded(&kb.as_token(&token), tail());
    let run = run_of(&kb, id);
    assert_eq!(
        (run.recorder.as_str(), run.recorder_role),
        ("implementer@i1", RecorderRole::Implementer)
    );
    let r = &run.report;
    assert_eq!(r.command, "./check --fast");
    assert_eq!(r.cwd, "sub");
    assert_eq!(r.tree.as_deref(), Some(TREE));
    assert_eq!(r.base.as_deref(), Some(COMMIT));
    assert_eq!(r.task.as_deref(), Some(a.as_str()));
    assert_eq!(r.started_at, *STARTED);
    assert_eq!(r.duration_ms, Some(200_000));
    assert!(r.clean);

    let again = call(&kb.as_token(&token), tail()).unwrap_err();
    assert_eq!(again.code, ErrorCode::Unauthorized, "single use: {again:?}");
    assert!(
        again.message.contains("spent, expired or wrong"),
        "{again:?}"
    );
    assert_eq!(rows(&kb), 1);
}

/// The key's hash is the row's, so a backend that never saw the begin — a restarted `jkb serve` —
/// finishes the run with the key minted before it.
#[test]
fn a_finish_key_outlives_the_backend_that_minted_it() {
    let kb = Kb::new();
    let token = begun(&kb.op, head(None));
    assert_eq!(unfinished(&kb), 1);
    let restarted = LocalBackend::new(kb.db.clone()).with_caller(Caller::Token(token.clone()));
    recorded(&restarted, tail());
    assert_eq!((rows(&kb), unfinished(&kb)), (1, 0));
    // A key that does not parse, and one naming the row with the wrong secret, are refused.
    for bad in [
        format!("{CHECK_RECORD_PREFIX}{}", "0".repeat(64)),
        format!(
            "{}{}",
            &token[..token.len() - 1],
            if token.ends_with('0') { '1' } else { '0' }
        ),
    ] {
        let e = call(&kb.as_token(&bad), tail()).unwrap_err();
        assert_eq!(e.code, ErrorCode::Unauthorized, "{e:?}");
    }
}

/// A record credential runs `check.finish` and nothing else — driven from every op, so a new one is
/// covered without anyone adding it here — and a refused op does not spend it.
#[test]
fn a_record_credential_runs_no_other_op() {
    let kb = Kb::new();
    let token = begun(&kb.op, head(None));
    let as_credential = kb.as_token(&token);
    for request in crate::tests::samples() {
        let op = request.op();
        if op == "check.finish" {
            continue;
        }
        let e = as_credential
            .call(request)
            .expect_err(&format!("{op} ran through a record credential"));
        assert_eq!(e.code, ErrorCode::Forbidden, "{op}: {e:?}");
        assert!(
            e.message.contains("record credential finishes its one run"),
            "{op} is refused by the one-op rule, not by chance: {e:?}"
        );
    }
    recorded(&as_credential, tail());
}

/// `check.finish` is a record credential's alone: a ticket, a grant and the operator are refused it.
#[test]
fn only_a_record_credential_finishes_a_run() {
    let kb = Kb::new();
    let a = kb.task("task a");
    let ticket = kb.ticket_token(Some(("implementer", "i1")), "tool-1");
    begun(&kb.as_token(&ticket), head(Some(&a)));
    for who in [
        kb.as_token(&ticket),
        kb.grant("coordinator", None),
        kb.as_token(&kb.container),
        kb.op.clone(),
    ] {
        let e = call(&who, tail()).unwrap_err();
        assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
    }
    assert_eq!(rows(&kb), 0);
}

/// A begin is refused exactly as the record it stands for would be, and mints nothing.
#[test]
fn a_begin_is_held_to_the_record_s_rules() {
    let kb = Kb::new();
    let a = kb.task("task a");
    let b = kb.task("task b");
    let imp = kb.ticket("implementer", "i1");
    refused(&imp, head(None));
    begun(&imp, head(Some(&a)));
    let before = unfinished(&kb);
    let e = refused(&imp, head(Some(&b)));
    assert!(e.message.contains("check.begin"), "{e:?}");
    refused(&kb.ticket("designer", "d1"), head(Some(&a)));
    assert_eq!(unfinished(&kb), before, "no row allocated");
    // No source field: a begun run is always local.
    let mut ci = head(None);
    ci["source"] = json!("ci");
    assert!(serde_json::from_value::<Request>(ci).is_err());
}

/// The failure this pins: an implementer bound to its task (by `jkb task start`) ran `jkb check run`
/// with no `--task`, its begin was refused as writing what no one task owns, and the fallback record
/// at the end met the backgrounded call's released ticket — so the run went unrecorded. A bound
/// caller's begin and record now default the task to the one it is held to, and to nothing else: an
/// unbound one is still refused, and a bound one naming another task still is.
#[test]
fn a_bound_worker_s_run_naming_no_task_is_its_own_task_s() {
    let kb = Kb::new();
    let a = kb.task("task a");
    let b = kb.task("task b");

    // Unbound: naming none is refused, begin and record alike.
    let imp = kb.ticket("implementer", "i1");
    refused(&imp, head(None));
    refused(&imp, local(None));
    // Bound by its first task write, as `jkb task start` binds it.
    call(&imp, json!({ "op": "role.bind", "uid": a })).unwrap();

    let before = unfinished(&kb);
    let ticket = kb.ticket_token(Some(("implementer", "i1")), "tool-2");
    let token = begun(&kb.as_token(&ticket), head(None));
    assert_eq!(unfinished(&kb), before + 1);
    kb.tickets.release("s", None, Some("tool-2")).unwrap();
    let id = recorded(&kb.as_token(&token), tail());
    let run = run_of(&kb, id);
    assert_eq!(
        run.report.task.as_deref(),
        Some(a.as_str()),
        "the bound task"
    );
    assert_eq!(run.recorder_role, RecorderRole::Implementer);

    let id = recorded(&imp, local(None));
    assert_eq!(run_of(&kb, id).report.task.as_deref(), Some(a.as_str()));

    // Naming another task is refused as before.
    refused(&imp, head(Some(&b)));
    refused(&imp, local(Some(&b)));

    // A reviewer bound to its task, the same.
    let rev = kb.ticket("reviewer", "r1");
    refused(&rev, head(None));
    call(&rev, json!({ "op": "role.bind", "uid": b })).unwrap();
    let id = recorded(&rev, local(None));
    let run = run_of(&kb, id);
    assert_eq!(run.report.task.as_deref(), Some(b.as_str()));
    assert_eq!(run.recorder_role, RecorderRole::Reviewer);
}

/// A key whose run started a day ago or more finishes nothing, even before the sweep has run.
#[test]
fn a_finish_key_past_its_day_finishes_nothing() {
    let kb = Kb::new();
    let mut old = head(None);
    old["started_at"] = json!(started(25 * 3_600_000));
    let token = begun(&kb.op, old);
    let e = call(&kb.as_token(&token), tail()).unwrap_err();
    assert_eq!(e.code, ErrorCode::Unauthorized, "{e:?}");
    assert_eq!(rows(&kb), 0);
}

/// `attest.release` — one tool call's end, a subagent's stop, the session's end — leaves running
/// rows alone: a run's key is its row's, and outlives the agent that began it by up to a day.
#[test]
fn attest_release_leaves_running_rows_alone() {
    let kb = Kb::new();
    let a = kb.task("task a");
    let i1 = kb.ticket_token(Some(("implementer", "i1")), "tool-1");
    let main = kb.ticket_token(None, "tool-3");
    let t1 = begun(&kb.as_token(&i1), head(Some(&a)));
    let t3 = begun(&kb.as_token(&main), head(None));
    let container = kb.as_token(&kb.container);
    let release = |r: Value| call(&container, r).unwrap();
    release(json!({ "op": "attest.release", "session": "s", "tool_use_id": "tool-1" }));
    release(json!({ "op": "attest.release", "session": "s", "agent_id": "i1" }));
    release(json!({ "op": "attest.release", "session": "s" }));
    assert_eq!(unfinished(&kb), 2);
    recorded(&kb.as_token(&t1), tail());
    recorded(&kb.as_token(&t3), tail());
    assert_eq!(rows(&kb), 2);
}

/// One recorder's running rows are capped, so a loop of begins cannot fill the table.
#[test]
fn running_rows_are_capped_per_recorder() {
    let kb = Kb::new();
    let main = kb.as_token(&kb.ticket_token(None, "tool-1"));
    let cap = usize::try_from(jkb_core::check_run::MAX_RUNNING_PER_RECORDER).unwrap();
    for _ in 0..cap {
        begun(&main, head(None));
    }
    let e = call(&main, head(None)).unwrap_err();
    assert_eq!(e.code, ErrorCode::Busy, "{e:?}");
    assert!(e.message.contains("64"), "{e:?}");
    // Another recorder still may.
    begun(&kb.op, head(None));
}

/// A finish refused for its result fills nothing and spends nothing, and the retry records exactly
/// one row.
#[test]
fn a_failed_finish_keeps_its_credential_for_the_retry() {
    let kb = Kb::new();
    let token = begun(&kb.op, head(None));
    let mut bad = tail();
    bad["steps"] = json!((0..=jkb_types::check::MAX_STEPS)
        .map(|n| json!({ "name": format!("s{n}"), "status": "pass" }))
        .collect::<Vec<_>>());
    let e = call(&kb.as_token(&token), bad).unwrap_err();
    assert_ne!(e.code, ErrorCode::Unauthorized, "{e:?}");
    assert_eq!(unfinished(&kb), 1, "still running");
    recorded(&kb.as_token(&token), tail());
    assert_eq!((rows(&kb), unfinished(&kb)), (1, 0));
}
