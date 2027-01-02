use jkb_types::check::{
    CheckOutcome, CheckRunHead, CheckRunReport, CheckRunTail, CheckSource, CheckStep, FinishedVia,
    RecorderRole, RerunReason, Reuse, RunState, StepStatus, Uncovered, MAX_EXCERPT, MAX_REACH,
    MAX_STEPS, MAX_STEP_NAME, REACH_ALL,
};
use proptest::prelude::*;

use super::{
    abandon_expired, allocate, cover, finish_by_key, finish_key_live, get, get_stored,
    parse_finish_key, record, reusable, show, show_unfinished, waive, Allocation, Selector,
    StoredRun, MAX_RUNNING_PER_RECORDER, TRUSTED_LOCAL,
};
use crate::task::{create, NewTask};
use crate::Db;

const C1: &str = "1111111111111111111111111111111111111111";
const C2: &str = "2222222222222222222222222222222222222222";
const T1: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const T2: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const B1: &str = "cccccccccccccccccccccccccccccccccccccccc";
const CMD: &str = "./scripts/check.sh --fast --base main";
const AT: &str = "2026-12-20T09:33:29.789Z";

fn local(outcome: CheckOutcome) -> CheckRunReport {
    CheckRunReport {
        repo: "jkb".into(),
        source: CheckSource::Local,
        command: CMD.into(),
        cwd: String::new(),
        commit_sha: C1.into(),
        tree: Some(T1.into()),
        base: Some(B1.into()),
        clean: true,
        outcome,
        exit_code: Some(i32::from(outcome != CheckOutcome::Pass)),
        duration_ms: Some(1200),
        steps: None,
        scope: None,
        excerpt: None,
        url: None,
        forge: None,
        artifacts: None,
        run_id: None,
        run_attempt: None,
        task: None,
        started_at: AT.into(),
    }
}

fn ci(outcome: CheckOutcome, url: &str) -> CheckRunReport {
    CheckRunReport {
        source: CheckSource::Ci,
        command: "ci/test".into(),
        tree: None,
        base: None,
        exit_code: None,
        url: Some(url.into()),
        forge: Some("github".into()),
        run_id: Some(7),
        run_attempt: Some(1),
        ..local(outcome)
    }
}

fn step(name: &str, status: StepStatus, detail: Option<&str>) -> CheckStep {
    CheckStep {
        name: name.into(),
        status,
        secs: Some(3),
        detail: detail.map(Into::into),
        reach: None,
    }
}

fn put(db: &Db, r: CheckRunReport, role: RecorderRole) -> crate::Result<i64> {
    db.write_txn("t", move |c, m| record(c, m, &r, "agent@1", role))
}

fn verdict(db: &Db, tree: &str, command: &str, cwd: &str, base: Option<&str>) -> Reuse {
    let (tree, command, cwd, base) = (
        tree.to_owned(),
        command.to_owned(),
        cwd.to_owned(),
        base.map(str::to_owned),
    );
    db.read(move |c| reusable(c, "jkb", &tree, &command, &cwd, base.as_deref()))
        .unwrap()
}

fn reason(r: &Reuse) -> Option<RerunReason> {
    match r {
        Reuse::Reusable { .. } => None,
        Reuse::Rerun { reason, .. } => Some(*reason),
    }
}

#[test]
fn a_record_round_trips() {
    let db = Db::open_in_memory().unwrap();
    let task = db
        .write_txn("t", |c, m| {
            create(
                c,
                m,
                &NewTask::new("task:c", "C", crate::task::Under::inbox_of("t")),
            )
        })
        .unwrap();
    let mut r = local(CheckOutcome::Fail);
    r.task = Some("task:c".into());
    r.excerpt = Some("boom".into());
    r.steps = Some(vec![
        step("rustfmt (check)", StepStatus::Pass, None),
        step("ui", StepStatus::Skip, Some("pnpm not found")),
        step("tests", StepStatus::Fail, None),
    ]);
    r.scope = Some(vec![
        step("rustfmt (check)", StepStatus::Pass, None),
        step("ui", StepStatus::Skip, Some("ui/ unchanged")),
    ]);
    let id = put(&db, r.clone(), RecorderRole::Implementer).unwrap();
    let run = db.read(move |c| get(c, id)).unwrap().unwrap();
    assert_eq!(run.report, r);
    assert_eq!(run.recorder, "agent@1");
    assert_eq!(run.recorder_role, RecorderRole::Implementer);
    assert!(run.waived_by.is_none());
    let task_id: Option<i64> = db
        .read(move |c| {
            Ok(
                c.query_row("SELECT task_id FROM check_runs WHERE id = ?1", [id], |r| {
                    r.get(0)
                })?,
            )
        })
        .unwrap();
    assert_eq!(task_id, Some(task.get()));
    assert_eq!(run.not_passed().len(), 2);
    // `show` finds it by commit and by tree, once.
    let by = db
        .read(|c| show(c, "jkb", &[Selector::Commit(C1), Selector::Tree(T1)]))
        .unwrap();
    assert_eq!(by.len(), 1);
    assert!(db
        .read(|c| show(c, "jkb", &[Selector::Commit(C2)]))
        .unwrap()
        .is_empty());
}

#[test]
fn a_ci_row_is_recorded_once_per_job_url() {
    let db = Db::open_in_memory().unwrap();
    let a = put(
        &db,
        ci(CheckOutcome::Fail, "https://ci/1"),
        RecorderRole::Operator,
    )
    .unwrap();
    let again = put(
        &db,
        ci(CheckOutcome::Fail, "https://ci/1"),
        RecorderRole::Operator,
    )
    .unwrap();
    assert_eq!(a, again, "a re-run fetch duplicates nothing");
    let rerun = put(
        &db,
        ci(CheckOutcome::Pass, "https://ci/2"),
        RecorderRole::Operator,
    )
    .unwrap();
    assert_ne!(a, rerun, "a re-run job has its own url and row");
    let n: i64 = db
        .read(|c| Ok(c.query_row("SELECT count(*) FROM check_runs", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(n, 2);
}

/// A CI row names its run, so a waiver can be judged per run; a local row names none.
#[test]
fn a_ci_row_without_its_run_is_refused_and_a_local_row_names_none() {
    let db = Db::open_in_memory().unwrap();
    let mut r = ci(CheckOutcome::Fail, "https://ci/1");
    r.run_id = None;
    let e = put(&db, r, RecorderRole::Operator).unwrap_err();
    assert!(e.to_string().contains("run_id"), "{e}");
    let mut r = ci(CheckOutcome::Fail, "https://ci/1");
    r.run_attempt = Some(0);
    assert!(put(&db, r, RecorderRole::Operator).is_err());
    let mut l = local(CheckOutcome::Pass);
    l.run_id = Some(3);
    let e = put(&db, l, RecorderRole::Operator).unwrap_err();
    assert!(e.to_string().contains("run_id"), "{e}");
    let id = put(
        &db,
        ci(CheckOutcome::Fail, "https://ci/2"),
        RecorderRole::Operator,
    )
    .unwrap();
    let got = db.read(move |c| get(c, id)).unwrap().unwrap();
    assert_eq!(
        (got.report.run_id, got.report.run_attempt),
        (Some(7), Some(1))
    );
    assert!(got.report.scope.is_none());
}

/// A row recorded before rows named their run (its `run_id` NULL) is given its run by the next
/// fetch of the same page, so its waiver counts again; a row that names one keeps it.
#[test]
fn a_dedup_hit_backfills_the_run_of_a_row_that_names_none() {
    let db = Db::open_in_memory().unwrap();
    let id = put(
        &db,
        ci(CheckOutcome::Fail, "https://ci/1"),
        RecorderRole::Operator,
    )
    .unwrap();
    db.write_txn("t", move |c, _| {
        c.execute(
            "UPDATE check_runs SET run_id = NULL, run_attempt = NULL WHERE id = ?1",
            [id],
        )?;
        Ok(())
    })
    .unwrap();
    let again = put(
        &db,
        ci(CheckOutcome::Fail, "https://ci/1"),
        RecorderRole::Operator,
    )
    .unwrap();
    assert_eq!(id, again);
    let got = db.read(move |c| get(c, id)).unwrap().unwrap();
    assert_eq!(
        (got.report.run_id, got.report.run_attempt),
        (Some(7), Some(1))
    );
    let mut other = ci(CheckOutcome::Fail, "https://ci/1");
    other.run_id = Some(8);
    put(&db, other, RecorderRole::Operator).unwrap();
    let got = db.read(move |c| get(c, id)).unwrap().unwrap();
    assert_eq!(got.report.run_id, Some(7), "a named run is never rewritten");
}

/// Each table CHECK fires on a row the callee would never write — the schema holds without it.
#[test]
fn the_table_checks_fire() {
    let db = Db::open_in_memory().unwrap();
    let insert = |extra: &'static str, values: &'static str| {
        db.write_txn("t", move |c, _| {
            c.execute(
                &format!(
                    "INSERT INTO check_runs (repo, source, command, cwd, commit_sha, tree, clean,
                         outcome, recorder, recorder_role, started_at, recorded_at{extra})
                     VALUES {values}"
                ),
                [],
            )?;
            Ok(())
        })
    };
    let base = "('jkb', 'local', 'x', '', 'c', 't', 1, 'pass', 'a', 'operator', 'n', 'n'";
    // The base row itself is fine.
    insert("", Box::leak(format!("{base})").into_boxed_str())).unwrap();
    for (what, extra, tail) in [
        ("url on a local row", ", url", ", 'https://x')"),
        ("waived_by without waived_at", ", waived_by", ", 'op')"),
    ] {
        let values = Box::leak(format!("{base}{tail}").into_boxed_str());
        assert!(insert(extra, values).is_err(), "{what}");
    }
    let ci_exit = "('jkb', 'ci', 'w/j', '', 'c', NULL, 1, 'fail', 'a', 'operator', 'n', 'n', 3)";
    assert!(
        insert(", exit_code", ci_exit).is_err(),
        "exit_code on a ci row"
    );
    let no_tree = "('jkb', 'local', 'x', '', 'c', NULL, 1, 'pass', 'a', 'operator', 'n', 'n')";
    assert!(insert("", no_tree).is_err(), "a local row without a tree");
    let bad_role = "('jkb', 'local', 'x', '', 'c', 't', 1, 'pass', 'a', 'designer', 'n', 'n')";
    assert!(
        insert("", bad_role).is_err(),
        "a role outside the writer set"
    );
}

#[test]
fn record_refuses_a_report_that_contradicts_itself() {
    let db = Db::open_in_memory().unwrap();
    let refused = |r: CheckRunReport, what: &str| {
        let e = put(&db, r, RecorderRole::Operator).unwrap_err();
        assert!(
            matches!(e, crate::Error::Types(jkb_types::Error::Validation(_))),
            "{what}: {e}"
        );
    };
    let mut r = local(CheckOutcome::Pass);
    r.url = Some("https://x".into());
    refused(r, "a ci field on a local row");
    let mut r = local(CheckOutcome::Pass);
    r.exit_code = Some(2);
    refused(r, "pass with a non-zero exit");
    let mut r = local(CheckOutcome::Pass);
    r.steps = Some(vec![step("a", StepStatus::Fail, None)]);
    refused(r, "a fail step under a pass");
    let mut r = local(CheckOutcome::Pass);
    r.commit_sha = "not-hex".into();
    refused(r, "an object id that is not hex");
    let mut r = local(CheckOutcome::Pass);
    r.tree = Some("abc".into());
    refused(r, "an abbreviated tree");
    let mut r = local(CheckOutcome::Pass);
    r.tree = None;
    refused(r, "a local row without a tree");
    let mut r = ci(CheckOutcome::Fail, "https://ci/1");
    r.exit_code = Some(1);
    refused(r, "an exit code on a ci row");
    let mut r = ci(CheckOutcome::Fail, "https://ci/1");
    r.url = None;
    refused(r, "a ci row without its url");
    let mut r = local(CheckOutcome::Pass);
    r.started_at = "yesterday".into();
    refused(r, "a malformed timestamp");
    let mut r = local(CheckOutcome::Pass);
    r.cwd = "../elsewhere".into();
    refused(r, "a cwd outside the checkout");
    let mut r = local(CheckOutcome::Pass);
    r.task = Some("task:nope".into());
    let e = put(&db, r, RecorderRole::Operator).unwrap_err();
    assert!(
        matches!(e, crate::Error::Types(jkb_types::Error::NotFound(_))),
        "{e}"
    );
}

#[test]
fn caps_refuse_too_many_steps_and_truncate_text_to_its_limits() {
    let db = Db::open_in_memory().unwrap();
    let mut r = local(CheckOutcome::Pass);
    r.steps = Some(vec![step("s", StepStatus::Pass, None); MAX_STEPS + 1]);
    assert!(
        put(&db, r, RecorderRole::Operator).is_err(),
        "over 500 steps"
    );
    let mut r = local(CheckOutcome::Pass);
    r.steps = Some(vec![step("s", StepStatus::Pass, None); MAX_STEPS]);
    put(&db, r, RecorderRole::Operator).unwrap();

    let mut r = local(CheckOutcome::Fail);
    // 'é' is two bytes, so the 8 KB cut lands inside one and must move forward to a boundary.
    let out = format!("HEAD{}", "é".repeat(MAX_EXCERPT));
    r.excerpt = Some(out.clone());
    r.steps = Some(vec![step(
        &"n".repeat(MAX_STEP_NAME + 50),
        StepStatus::Fail,
        None,
    )]);
    let id = put(&db, r, RecorderRole::Operator).unwrap();
    let run = db.read(move |c| get(c, id)).unwrap().unwrap();
    let kept = run.report.excerpt.unwrap();
    assert!(kept.len() <= MAX_EXCERPT && out.ends_with(&kept) && !kept.contains("HEAD"));
    assert!(kept.len() >= MAX_EXCERPT - 1);
    assert_eq!(run.report.steps.unwrap()[0].name.len(), MAX_STEP_NAME);
}

#[test]
fn reuse_takes_the_newest_matching_trusted_local_run() {
    let db = Db::open_in_memory().unwrap();
    assert_eq!(
        reason(&verdict(&db, T1, CMD, "", Some(B1))),
        Some(RerunReason::NoRun)
    );
    let mut pass = local(CheckOutcome::Pass);
    pass.steps = Some(vec![
        step("tests", StepStatus::Pass, None),
        step("ui", StepStatus::Skip, Some("pnpm not found")),
    ]);
    // Its scope ran the ui: the skip is the machine's, which the grant lists.
    pass.scope = Some(vec![
        step("tests", StepStatus::Pass, None),
        step("ui", StepStatus::Pass, Some("changes ui/app/x.ts")),
    ]);
    put(&db, pass, RecorderRole::Implementer).unwrap();
    match verdict(&db, T1, CMD, "", Some(B1)) {
        Reuse::Reusable { run, skipped } => {
            assert_eq!(run.report.tree.as_deref(), Some(T1));
            assert_eq!(skipped.len(), 1);
            assert_eq!(skipped[0].detail.as_deref(), Some("pnpm not found"));
        }
        other @ Reuse::Rerun { .. } => panic!("{other:?}"),
    }
    // Any part of the key differing is no run at all.
    for (tree, cmd, cwd, base) in [
        (T2, CMD, "", Some(B1)),
        (T1, "./scripts/check.sh --fast", "", Some(B1)),
        (T1, CMD, "crates", Some(B1)),
        (T1, CMD, "", None),
        (T1, CMD, "", Some(C2)),
    ] {
        assert_eq!(
            reason(&verdict(&db, tree, cmd, cwd, base)),
            Some(RerunReason::NoRun),
            "{tree} {cmd} {cwd} {base:?}"
        );
    }
    // A newer failure on the same key is not hidden behind the older pass.
    put(&db, local(CheckOutcome::Fail), RecorderRole::Reviewer).unwrap();
    assert_eq!(
        reason(&verdict(&db, T1, CMD, "", Some(B1))),
        Some(RerunReason::Failed)
    );
    // A newer pass on a dirty tree is not reusable either.
    let mut dirty = local(CheckOutcome::Pass);
    dirty.clean = false;
    put(&db, dirty, RecorderRole::Implementer).unwrap();
    assert_eq!(
        reason(&verdict(&db, T1, CMD, "", Some(B1))),
        Some(RerunReason::Dirty)
    );
    let mut cancelled = local(CheckOutcome::Cancelled);
    cancelled.exit_code = Some(130);
    put(&db, cancelled, RecorderRole::Implementer).unwrap();
    assert_eq!(
        reason(&verdict(&db, T1, CMD, "", Some(B1))),
        Some(RerunReason::Cancelled)
    );
}

#[test]
fn a_ci_row_never_satisfies_reuse() {
    let db = Db::open_in_memory().unwrap();
    let mut row = ci(CheckOutcome::Pass, "https://ci/1");
    row.command = CMD.into();
    row.tree = Some(T1.into());
    put(&db, row, RecorderRole::Operator).unwrap();
    assert_eq!(
        reason(&verdict(&db, T1, CMD, "", None)),
        Some(RerunReason::NoRun)
    );
}

#[test]
fn the_waiver_is_changelogged_undoable_and_only_for_failing_ci_rows() {
    let db = Db::open_in_memory().unwrap();
    let fail = put(
        &db,
        ci(CheckOutcome::Fail, "https://ci/1"),
        RecorderRole::Operator,
    )
    .unwrap();
    let pass = put(
        &db,
        ci(CheckOutcome::Pass, "https://ci/2"),
        RecorderRole::Operator,
    )
    .unwrap();
    let mut lf = local(CheckOutcome::Fail);
    lf.tree = Some(T1.into());
    let local_fail = put(&db, lf, RecorderRole::Operator).unwrap();
    for id in [pass, local_fail] {
        assert!(
            db.write_txn("t", move |c, m| waive(c, m, id, "operator", false))
                .is_err(),
            "#{id} is refused"
        );
    }
    let run = db
        .write_txn("t", move |c, m| waive(c, m, fail, "operator", false))
        .unwrap();
    assert_eq!(run.waived_by.as_deref(), Some("operator"));
    assert!(run.waived_at.is_some());
    // A waived failure is still a failure to reuse; and reuse never reads ci rows anyway.
    // Undo puts the NULLs back.
    db.write_txn("t", crate::undo::undo_last).unwrap();
    let back = db.read(move |c| get(c, fail)).unwrap().unwrap();
    assert!(back.waived_by.is_none() && back.waived_at.is_none());
    // Clearing what is not waived writes nothing; waiving then clearing does.
    db.write_txn("t", move |c, m| waive(c, m, fail, "operator", true))
        .unwrap();
    db.write_txn("t", move |c, m| waive(c, m, fail, "operator", false))
        .unwrap();
    let cleared = db
        .write_txn("t", move |c, m| waive(c, m, fail, "operator", true))
        .unwrap();
    assert!(cleared.waived_by.is_none());
}

#[test]
fn a_waived_failing_local_key_still_reads_failed() {
    // A waiver is CI-only, so the nearest local analogue: a newer failure stays `Failed` whatever
    // else is recorded on the commit.
    let db = Db::open_in_memory().unwrap();
    put(&db, local(CheckOutcome::Fail), RecorderRole::Implementer).unwrap();
    let id = put(
        &db,
        ci(CheckOutcome::Fail, "https://ci/1"),
        RecorderRole::Operator,
    )
    .unwrap();
    db.write_txn("t", move |c, m| waive(c, m, id, "operator", false))
        .unwrap();
    assert_eq!(
        reason(&verdict(&db, T1, CMD, "", Some(B1))),
        Some(RerunReason::Failed)
    );
}

#[test]
fn every_recorder_role_is_trusted() {
    // The table admits exactly these roles; a role added to it later must be added here on purpose.
    assert_eq!(TRUSTED_LOCAL, RecorderRole::ALL.as_slice());
}

/// A passing run of `CMD` on `T1` with the ui skipped as "ui/ unchanged" — run #68 of the review that
/// found this — with or without the scope that says so.
fn ui_skipped(scope: bool) -> CheckRunReport {
    let mut r = local(CheckOutcome::Pass);
    r.steps = Some(vec![
        step("tests", StepStatus::Pass, None),
        step("ui", StepStatus::Skip, Some("ui/ unchanged")),
    ]);
    r.scope = scope.then(|| {
        vec![
            step(
                "tests",
                StepStatus::Pass,
                Some("changes crates/jkb-cli/src/a.rs"),
            ),
            step("ui", StepStatus::Skip, Some("ui/ unchanged")),
        ]
    });
    r
}

fn uncovered_of(r: &Reuse) -> Vec<Uncovered> {
    match r {
        Reuse::Rerun { uncovered, .. } => uncovered.clone(),
        Reuse::Reusable { .. } => Vec::new(),
    }
}

fn plan_step(name: &str, status: StepStatus, detail: Option<&str>) -> CheckStep {
    CheckStep {
        secs: None,
        ..step(name, status, detail)
    }
}

#[test]
fn a_run_that_skipped_steps_and_recorded_no_scope_is_not_reusable() {
    let db = Db::open_in_memory().unwrap();
    put(&db, ui_skipped(false), RecorderRole::Implementer).unwrap();
    let v = verdict(&db, T1, CMD, "", Some(B1));
    assert_eq!(reason(&v), Some(RerunReason::Unscoped), "{v:?}");
    let u = uncovered_of(&v);
    assert_eq!(u.len(), 1);
    assert_eq!(u[0].step, "ui");
    assert_eq!(u[0].skipped.as_deref(), Some("ui/ unchanged"));
    assert!(
        u[0].sentence()
            .starts_with("the recorded run skipped ui (ui/ unchanged) but this tree"),
        "{}",
        u[0].sentence()
    );
    // Nothing skipped, or nothing reported per step: nothing a scope could have left out.
    for steps in [Some(vec![step("tests", StepStatus::Pass, None)]), None] {
        let mut r = local(CheckOutcome::Pass);
        r.steps = steps;
        put(&db, r, RecorderRole::Implementer).unwrap();
        assert!(matches!(
            verdict(&db, T1, CMD, "", Some(B1)),
            Reuse::Reusable { .. }
        ));
    }
}

/// The review that found this: `jkb check reuse` granted run #68, whose fast tier skipped the ui
/// as "ui/ unchanged", for a checkout of the same tree whose change — measured from the same `--base`
/// ref after it moved — reaches ui/. Held to the asking checkout's scope, the grant is refused,
/// naming the step and the paths.
#[test]
fn a_run_that_skipped_the_ui_is_not_granted_for_a_tree_that_changes_ui() {
    let db = Db::open_in_memory().unwrap();
    put(&db, ui_skipped(true), RecorderRole::Implementer).unwrap();
    let granted = verdict(&db, T1, CMD, "", Some(B1));
    assert!(matches!(granted, Reuse::Reusable { .. }), "{granted:?}");
    let changes_ui = || {
        Ok(vec![
            plan_step(
                "tests",
                StepStatus::Pass,
                Some("changes crates/jkb-cli/src/a.rs"),
            ),
            plan_step("ui", StepStatus::Pass, Some("changes ui/app/src/x.ts")),
        ])
    };
    let v = cover(granted.clone(), changes_ui);
    assert_eq!(reason(&v), Some(RerunReason::Uncovered), "{v:?}");
    let u = uncovered_of(&v);
    assert_eq!(u.len(), 1, "{u:?}");
    assert_eq!(
        u[0].sentence(),
        "the recorded run skipped ui (ui/ unchanged) but this tree changes ui/app/src/x.ts"
    );
    // The same scope as the run's: granted, and its skips still listed.
    let same = || {
        Ok(vec![
            plan_step("tests", StepStatus::Pass, None),
            plan_step("ui", StepStatus::Skip, Some("ui/ unchanged")),
        ])
    };
    match cover(granted.clone(), same) {
        Reuse::Reusable { skipped, .. } => assert_eq!(skipped.len(), 1),
        other @ Reuse::Rerun { .. } => panic!("{other:?}"),
    }
    // A step the run's scope does not name at all is not covered either.
    let more = || {
        Ok(vec![
            plan_step("tests", StepStatus::Pass, None),
            plan_step("ui", StepStatus::Skip, Some("ui/ unchanged")),
            plan_step("new step", StepStatus::Pass, Some("changes x")),
        ])
    };
    let v = cover(granted.clone(), more);
    assert_eq!(reason(&v), Some(RerunReason::Uncovered));
    assert_eq!(uncovered_of(&v)[0].step, "new step");
    // An unknown scope is never covered: an error, nothing written, a step whose scope check failed.
    for (plan, want) in [
        (Err("the scope run exited 2".to_owned()), "exited 2"),
        (Ok(Vec::new()), "wrote no scope"),
        (
            Ok(vec![plan_step("ui", StepStatus::Fail, Some("exit 1"))]),
            "the scope check of ui failed: exit 1",
        ),
    ] {
        match cover(granted.clone(), move || plan) {
            Reuse::Rerun {
                reason: RerunReason::ScopeUnknown,
                detail: Some(d),
                newest: Some(_),
                ..
            } => assert!(d.contains(want), "{d}"),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn cover_asks_for_a_scope_only_of_a_grant_that_recorded_one() {
    let db = Db::open_in_memory().unwrap();
    let never =
        || -> Result<Vec<CheckStep>, String> { panic!("the command was asked for a scope") };
    // No run: passed through.
    let none = verdict(&db, T1, CMD, "", Some(B1));
    assert_eq!(reason(&cover(none, never)), Some(RerunReason::NoRun));
    // A grant without a scope (it skipped nothing): passed through, the command never run.
    let mut r = local(CheckOutcome::Pass);
    r.steps = Some(vec![step("tests", StepStatus::Pass, None)]);
    put(&db, r, RecorderRole::Implementer).unwrap();
    let granted = verdict(&db, T1, CMD, "", Some(B1));
    assert!(matches!(cover(granted, never), Reuse::Reusable { .. }));
    // A failure: passed through.
    put(&db, local(CheckOutcome::Fail), RecorderRole::Implementer).unwrap();
    let failed = verdict(&db, T1, CMD, "", Some(B1));
    assert_eq!(reason(&cover(failed, never)), Some(RerunReason::Failed));
}

#[test]
fn a_scope_is_capped_and_never_a_ci_jobs() {
    let db = Db::open_in_memory().unwrap();
    let mut row = ci(CheckOutcome::Pass, "https://ci/s");
    row.scope = Some(vec![step("ui", StepStatus::Pass, None)]);
    let err = put(&db, row, RecorderRole::Operator).unwrap_err();
    assert!(err.to_string().contains("no scope"), "{err}");
    let mut r = local(CheckOutcome::Pass);
    r.scope = Some(vec![step("s", StepStatus::Pass, None); MAX_STEPS + 1]);
    let err = put(&db, r, RecorderRole::Implementer).unwrap_err();
    assert!(err.to_string().contains("scope steps"), "{err}");
    let mut r = local(CheckOutcome::Pass);
    r.scope = Some(vec![step(
        &"n".repeat(MAX_STEP_NAME + 9),
        StepStatus::Pass,
        None,
    )]);
    let id = put(&db, r, RecorderRole::Implementer).unwrap();
    let run = db.read(move |c| get(c, id)).unwrap().unwrap();
    assert_eq!(run.report.scope.unwrap()[0].name.len(), MAX_STEP_NAME);
}

/// `step` with a reach.
fn reaching(name: &str, detail: Option<&str>, reach: &[&str]) -> CheckStep {
    CheckStep {
        reach: Some(reach.iter().map(|w| (*w).to_owned()).collect()),
        ..plan_step(name, StepStatus::Pass, detail)
    }
}

/// The review that found this: two scopes that both plan the crate steps as `pass`, one over
/// jkb-cli and jkb-core and one — the same tree, measured from an older merge-base that also changed
/// jkb-types — over jkb-types and its dependents as well. Run/skip agrees, so only the reach tells
/// them apart, and the narrower run does not cover the wider checkout.
#[test]
fn a_pass_over_fewer_crates_or_suites_does_not_cover_a_pass_over_more() {
    let db = Db::open_in_memory().unwrap();
    let mut r = local(CheckOutcome::Pass);
    r.steps = Some(vec![
        step("tests", StepStatus::Pass, None),
        step("shell tests", StepStatus::Pass, None),
    ]);
    r.scope = Some(vec![
        reaching(
            "tests",
            Some("changes crates/jkb-cli/src/a.rs"),
            &["jkb-cli", "jkb-core"],
        ),
        reaching("shell tests", None, &["cli.test.sh"]),
    ]);
    put(&db, r, RecorderRole::Implementer).unwrap();
    let granted = verdict(&db, T1, CMD, "", Some(B1));
    assert!(matches!(granted, Reuse::Reusable { .. }), "{granted:?}");
    let asking = |tests: &[&str], shell: &[&str]| {
        let (tests, shell) = (
            reaching("tests", Some("changes crates/jkb-types/src/b.rs"), tests),
            reaching("shell tests", None, shell),
        );
        move || Ok(vec![tests, shell])
    };
    // Wider crates: refused, naming what the run reached and what this tree reaches beyond it.
    let v = cover(
        granted.clone(),
        asking(&["jkb-cli", "jkb-core", "jkb-types"], &["cli.test.sh"]),
    );
    assert_eq!(reason(&v), Some(RerunReason::Uncovered), "{v:?}");
    let u = uncovered_of(&v);
    assert_eq!(u.len(), 1, "{u:?}");
    assert_eq!(
        u[0].sentence(),
        "the recorded run ran tests over only jkb-cli, jkb-core but this tree reaches jkb-types \
         too (changes crates/jkb-types/src/b.rs)"
    );
    // Wider suites: refused the same way.
    let v = cover(
        granted.clone(),
        asking(&["jkb-cli"], &["cli.test.sh", "types.test.sh"]),
    );
    let u = uncovered_of(&v);
    assert_eq!((u.len(), u[0].step.as_str()), (1, "shell tests"), "{v:?}");
    assert!(
        u[0].sentence().contains("reaches types.test.sh too"),
        "{}",
        u[0].sentence()
    );
    // The same reach, or a narrower one: granted.
    for (tests, shell) in [
        (&["jkb-cli", "jkb-core"][..], &["cli.test.sh"][..]),
        (&["jkb-core"][..], &[][..]),
    ] {
        let v = cover(granted.clone(), asking(tests, shell));
        assert!(matches!(v, Reuse::Reusable { .. }), "{v:?}");
    }
    // An asking ALL is wider than any list.
    let v = cover(granted.clone(), asking(&[REACH_ALL], &["cli.test.sh"]));
    assert_eq!(reason(&v), Some(RerunReason::Uncovered), "{v:?}");
    // An asking step that states no reach reaches the same thing whatever the change: covered.
    let v = cover(granted.clone(), || {
        Ok(vec![
            plan_step("tests", StepStatus::Pass, None),
            plan_step("shell tests", StepStatus::Pass, None),
        ])
    });
    assert!(matches!(v, Reuse::Reusable { .. }), "{v:?}");
}

#[test]
fn a_recorded_all_covers_every_reach_and_no_stated_reach_covers_none() {
    let db = Db::open_in_memory().unwrap();
    let record_tests = |reach: Option<&[&str]>| {
        let mut r = local(CheckOutcome::Pass);
        r.steps = Some(vec![step("tests", StepStatus::Pass, None)]);
        r.scope = Some(vec![match reach {
            Some(w) => reaching("tests", None, w),
            None => plan_step("tests", StepStatus::Pass, None),
        }]);
        put(&db, r, RecorderRole::Implementer).unwrap();
        verdict(&db, T1, CMD, "", Some(B1))
    };
    let wide = || Ok(vec![reaching("tests", None, &["jkb-cli", "jkb-types"])]);
    let all = record_tests(Some(&[REACH_ALL]));
    assert!(matches!(cover(all, wide), Reuse::Reusable { .. }));
    let unstated = record_tests(None);
    let v = cover(unstated, wide);
    assert_eq!(reason(&v), Some(RerunReason::Uncovered), "{v:?}");
    assert_eq!(
        uncovered_of(&v)[0].sentence(),
        "the recorded run ran tests with no stated reach but this tree reaches jkb-cli, jkb-types too"
    );
}

/// A daemon that predates the scope answers `check.reuse` by its older rule, granting a run that
/// skipped steps and recorded no scope. The client's `cover` refuses it on its own, so the rule holds
/// whatever the daemon's version — and never asks the command for a scope to do so.
#[test]
fn cover_refuses_a_scope_less_grant_that_skipped_steps() {
    let db = Db::open_in_memory().unwrap();
    let id = put(&db, ui_skipped(false), RecorderRole::Implementer).unwrap();
    let run = db.read(move |c| get(c, id)).unwrap().unwrap();
    let skipped = run.skipped();
    assert_eq!(skipped.len(), 1);
    let older_daemon = Reuse::Reusable {
        run: Box::new(run),
        skipped,
    };
    let never =
        || -> Result<Vec<CheckStep>, String> { panic!("the command was asked for a scope") };
    let v = cover(older_daemon, never);
    assert_eq!(reason(&v), Some(RerunReason::Unscoped), "{v:?}");
    assert_eq!(uncovered_of(&v)[0].step, "ui");
}

#[test]
fn a_reach_is_a_scope_steps_alone_and_is_capped() {
    let db = Db::open_in_memory().unwrap();
    let mut r = local(CheckOutcome::Pass);
    r.steps = Some(vec![reaching("tests", None, &["jkb-cli"])]);
    let err = put(&db, r, RecorderRole::Implementer).unwrap_err();
    assert!(err.to_string().contains("carries no reach"), "{err}");
    let mut r = local(CheckOutcome::Pass);
    let words: Vec<String> = (0..=MAX_REACH).map(|n| format!("c{n}")).collect();
    let refs: Vec<&str> = words.iter().map(String::as_str).collect();
    r.scope = Some(vec![reaching("tests", None, &refs)]);
    let err = put(&db, r, RecorderRole::Implementer).unwrap_err();
    assert!(err.to_string().contains("in the reach of tests"), "{err}");
    let mut r = local(CheckOutcome::Pass);
    r.scope = Some(vec![reaching("tests", None, &["jkb-cli", "jkb-core"])]);
    let id = put(&db, r, RecorderRole::Implementer).unwrap();
    let run = db.read(move |c| get(c, id)).unwrap().unwrap();
    assert_eq!(
        run.report.scope.unwrap()[0].reach.as_deref(),
        Some(&["jkb-cli".to_owned(), "jkb-core".to_owned()][..])
    );
}

#[derive(Debug, Clone)]
struct Row {
    tree: bool,
    cmd: bool,
    outcome: CheckOutcome,
    clean: bool,
}

fn arb_row() -> impl Strategy<Value = Row> {
    (
        any::<bool>(),
        any::<bool>(),
        prop_oneof![
            Just(CheckOutcome::Pass),
            Just(CheckOutcome::Fail),
            Just(CheckOutcome::Cancelled),
        ],
        any::<bool>(),
    )
        .prop_map(|(tree, cmd, outcome, clean)| Row {
            tree,
            cmd,
            outcome,
            clean,
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// For any sequence of recorded rows, `reusable` answers Reusable exactly when the newest row
    /// matching the key is a clean pass.
    #[test]
    fn reusable_iff_the_newest_match_is_a_clean_pass(rows in prop::collection::vec(arb_row(), 0..8)) {
        let db = Db::open_in_memory().unwrap();
        for r in &rows {
            let mut rep = local(r.outcome);
            rep.tree = Some(if r.tree { T1 } else { T2 }.into());
            rep.command = if r.cmd { CMD.into() } else { "other".into() };
            rep.clean = r.clean;
            put(&db, rep, RecorderRole::Implementer).unwrap();
        }
        let newest = rows.iter().rev().find(|r| r.tree && r.cmd);
        let expect = newest.is_some_and(|r| r.outcome == CheckOutcome::Pass && r.clean);
        let got = matches!(verdict(&db, T1, CMD, "", Some(B1)), Reuse::Reusable { .. });
        prop_assert_eq!(got, expect);
    }
}

// ---- allocated rows: begin allocates, a finish key fills once ----

/// A timestamp `ago_ms` before now.
fn ago(ago_ms: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    jkb_types::check::utc_timestamp(u64::try_from(now).unwrap() - ago_ms)
}

const HOUR: u64 = 3_600_000;

fn head_at(started_at: &str) -> CheckRunHead {
    CheckRunHead {
        repo: "jkb".into(),
        command: CMD.into(),
        cwd: String::new(),
        commit_sha: C1.into(),
        tree: T1.into(),
        base: Some(B1.into()),
        task: None,
        started_at: started_at.into(),
        clean_before: true,
    }
}

fn pass_tail() -> CheckRunTail {
    CheckRunTail {
        outcome: CheckOutcome::Pass,
        exit_code: Some(0),
        duration_ms: Some(10),
        steps: None,
        scope: None,
        excerpt: None,
        clean_after: true,
        from_file: false,
    }
}

fn alloc_as(db: &Db, head: CheckRunHead, recorder: &'static str) -> (i64, String) {
    match db
        .write_txn("t", move |c, m| {
            allocate(c, m, &head, recorder, RecorderRole::Implementer)
        })
        .unwrap()
    {
        Allocation::Allocated { id, key } => (id, key),
        other @ Allocation::AtCap { .. } => panic!("{other:?}"),
    }
}

fn alloc(db: &Db, head: CheckRunHead) -> (i64, String) {
    alloc_as(db, head, "agent@1")
}

fn fill(db: &Db, id: i64, key: &str, tail: CheckRunTail, via: FinishedVia) -> crate::Result<i64> {
    let hash = crate::roles::token_hash(key);
    db.write_txn("t", move |c, m| finish_by_key(c, m, id, &hash, tail, via))
}

fn stored_of(db: &Db, id: i64) -> StoredRun {
    db.read(move |c| get_stored(c, id)).unwrap().unwrap()
}

#[test]
fn a_finish_key_names_its_row_and_parses_only_in_its_shape() {
    let db = Db::open_in_memory().unwrap();
    let (id, key) = alloc(&db, head_at(&ago(0)));
    assert_eq!(parse_finish_key(&key), Some(id));
    assert!(key.starts_with(&format!("c_{id}_")));
    for bad in [
        "c_",
        "c_1",
        "c_1_",
        "c_0_aa",
        &format!("c_01_{}", "a".repeat(64)),
        &format!("c_1_{}", "a".repeat(63)),
        &format!("c_1_{}", "A".repeat(64)),
        &format!("c_-1_{}", "a".repeat(64)),
        &format!("t_1_{}", "a".repeat(64)),
        &format!("c_{}_{}", "9".repeat(20), "a".repeat(64)),
    ] {
        assert_eq!(parse_finish_key(bad), None, "{bad}");
    }
    // The row holds the hash, never the key.
    let stored: String = db
        .read(move |c| {
            Ok(c.query_row(
                "SELECT finish_key_hash FROM check_runs WHERE id = ?1",
                [id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(stored, crate::roles::token_hash(&key));
    assert!(!stored.contains(&key[key.len() - 64..]));
}

#[test]
fn an_allocated_row_is_running_and_unreadable_as_a_result_until_filled() {
    let db = Db::open_in_memory().unwrap();
    let (id, key) = alloc(&db, head_at(&ago(0)));
    let StoredRun::Unfinished(u) = stored_of(&db, id) else {
        panic!("running")
    };
    assert_eq!(u.state, RunState::Running);
    assert_eq!(u.recorder, "agent@1");
    assert_eq!(u.recorder_role, RecorderRole::Implementer);
    assert!(db.read(move |c| get(c, id)).unwrap().is_none());
    assert!(db
        .read(|c| show(c, "jkb", &[Selector::Commit(C1)]))
        .unwrap()
        .is_empty());
    assert_eq!(
        db.read(|c| show_unfinished(c, "jkb", &[Selector::Tree(T1)]))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        reason(&verdict(&db, T1, CMD, "", Some(B1))),
        Some(RerunReason::NoRun),
        "a running row is never a reusable pass"
    );
    let live_key = key.clone();
    assert!(db
        .read(move |c| finish_key_live(c, id, &crate::roles::token_hash(&live_key)))
        .unwrap());

    assert_eq!(
        fill(&db, id, &key, pass_tail(), FinishedVia::Post).unwrap(),
        id
    );
    let StoredRun::Finished(run) = stored_of(&db, id) else {
        panic!("finished")
    };
    assert_eq!(run.state, RunState::Finished);
    assert_eq!(run.finished_via, Some(FinishedVia::Post));
    assert_eq!(run.report.outcome, CheckOutcome::Pass);
    assert!(run.report.clean);
    assert!(matches!(
        verdict(&db, T1, CMD, "", Some(B1)),
        Reuse::Reusable { .. }
    ));
    assert!(!db
        .read(move |c| finish_key_live(c, id, &crate::roles::token_hash(&key)))
        .unwrap());
}

#[test]
fn a_finish_key_fills_its_row_once_and_nothing_else_fills_it() {
    let db = Db::open_in_memory().unwrap();
    let (id, key) = alloc(&db, head_at(&ago(0)));
    let (other, other_key) = alloc(&db, head_at(&ago(0)));
    let refused = |r: crate::Result<i64>, what: &str| match r {
        Err(crate::Error::Types(jkb_types::Error::NotFound(why))) => why,
        other => panic!("{what}: {other:?}"),
    };
    let why = refused(
        fill(&db, id, &other_key, pass_tail(), FinishedVia::Drop),
        "another row's key",
    );
    assert!(why.contains("not filled by this key"), "{why}");
    assert!(matches!(stored_of(&db, id), StoredRun::Unfinished(_)));
    // An invalid result fills nothing, and leaves the key live.
    let mut bad = pass_tail();
    bad.exit_code = Some(3);
    assert!(matches!(
        fill(&db, id, &key, bad, FinishedVia::Post),
        Err(crate::Error::Types(jkb_types::Error::Validation(_)))
    ));
    let mut failing = pass_tail();
    failing.outcome = CheckOutcome::Fail;
    failing.exit_code = Some(1);
    failing.clean_after = false;
    fill(&db, id, &key, failing, FinishedVia::Drop).unwrap();
    let why = refused(
        fill(&db, id, &key, pass_tail(), FinishedVia::Post),
        "a spent key",
    );
    assert!(why.contains("already finished"), "{why}");
    let StoredRun::Finished(run) = stored_of(&db, id) else {
        panic!()
    };
    assert_eq!(
        run.report.outcome,
        CheckOutcome::Fail,
        "the first fill stands"
    );
    assert!(!run.report.clean, "dirty at its end");
    assert_eq!(run.finished_via, Some(FinishedVia::Drop));
    let why = refused(
        fill(&db, 9999, &other_key, pass_tail(), FinishedVia::Post),
        "no such row",
    );
    assert!(why.contains("does not exist"), "{why}");
    fill(&db, other, &other_key, pass_tail(), FinishedVia::File).unwrap();
}

#[test]
fn a_post_and_a_drop_racing_fill_the_row_once() {
    let db = Db::open_in_memory().unwrap();
    let (id, key) = alloc(&db, head_at(&ago(0)));
    let threads: Vec<_> = [FinishedVia::Post, FinishedVia::Drop, FinishedVia::Post]
        .into_iter()
        .map(|via| {
            let (db, key) = (db.clone(), key.clone());
            std::thread::spawn(move || fill(&db, id, &key, pass_tail(), via).is_ok())
        })
        .collect();
    let filled = threads
        .into_iter()
        .map(|t| t.join().unwrap())
        .filter(|ok| *ok)
        .count();
    assert_eq!(filled, 1);
}

#[test]
fn a_row_past_its_day_is_refused_and_swept_to_abandoned() {
    let db = Db::open_in_memory().unwrap();
    let (old, old_key) = alloc(&db, head_at(&ago(25 * HOUR)));
    let (young, young_key) = alloc(&db, head_at(&ago(23 * HOUR)));
    let live = |id: i64, key: &str| {
        let hash = crate::roles::token_hash(key);
        db.read(move |c| finish_key_live(c, id, &hash)).unwrap()
    };
    assert!(
        !live(old, &old_key),
        "past its day before the sweep has run"
    );
    assert!(live(young, &young_key));
    assert!(fill(&db, old, &old_key, pass_tail(), FinishedVia::Post).is_err());
    let swept = db.write_txn("t", |c, m| abandon_expired(c, m)).unwrap();
    assert_eq!(swept, 1);
    let StoredRun::Unfinished(u) = stored_of(&db, old) else {
        panic!()
    };
    assert_eq!(u.state, RunState::Abandoned);
    assert!(
        matches!(stored_of(&db, young), StoredRun::Unfinished(u) if u.state == RunState::Running)
    );
    let why = match fill(&db, old, &old_key, pass_tail(), FinishedVia::Drop) {
        Err(crate::Error::Types(jkb_types::Error::NotFound(why))) => why,
        other => panic!("{other:?}"),
    };
    assert!(why.contains("abandoned"), "{why}");
    assert_eq!(
        reason(&verdict(&db, T1, CMD, "", Some(B1))),
        Some(RerunReason::NoRun),
        "an abandoned row is never reused"
    );
}

#[test]
fn the_sixty_fifth_running_row_of_one_recorder_is_refused() {
    let db = Db::open_in_memory().unwrap();
    for _ in 0..MAX_RUNNING_PER_RECORDER {
        alloc(&db, head_at(&ago(0)));
    }
    let head = head_at(&ago(0));
    let at_cap = db
        .write_txn("t", move |c, m| {
            allocate(c, m, &head, "agent@1", RecorderRole::Implementer)
        })
        .unwrap();
    assert_eq!(
        at_cap,
        Allocation::AtCap {
            running: MAX_RUNNING_PER_RECORDER
        }
    );
    // Another recorder is not held to this one's count.
    alloc_as(&db, head_at(&ago(0)), "agent@2");
}

#[test]
fn reuse_reads_the_newest_finished_run_by_its_start() {
    let db = Db::open_in_memory().unwrap();
    // A pass that started second, allocated first.
    let (id, key) = alloc(&db, head_at(&ago(HOUR)));
    fill(&db, id, &key, pass_tail(), FinishedVia::Post).unwrap();
    // A failure that started first but was recorded whole later (its begin failed), with a
    // higher id: it does not hide the newer pass.
    let mut late = local(CheckOutcome::Fail);
    late.started_at = ago(2 * HOUR);
    let late_id = put(&db, late, RecorderRole::Implementer).unwrap();
    assert!(late_id > id);
    match verdict(&db, T1, CMD, "", Some(B1)) {
        Reuse::Reusable { run, .. } => assert_eq!(run.id, id),
        other @ Reuse::Rerun { .. } => panic!("{other:?}"),
    }
    // A newer run still running hides nothing.
    alloc(&db, head_at(&ago(0)));
    match verdict(&db, T1, CMD, "", Some(B1)) {
        Reuse::Reusable { run, .. } => assert_eq!(run.id, id),
        other @ Reuse::Rerun { .. } => panic!("{other:?}"),
    }
}

#[test]
fn the_allocation_checks_fire() {
    let db = Db::open_in_memory().unwrap();
    let insert = |values: &'static str| {
        db.write_txn("t", move |c, _| {
            c.execute(
                &format!(
                    "INSERT INTO check_runs (repo, source, command, cwd, commit_sha, tree, clean,
                         outcome, recorder, recorder_role, started_at, recorded_at, state,
                         finish_key_hash, url, run_id)
                     VALUES {values}"
                ),
                [],
            )?;
            Ok(())
        })
    };
    insert("('jkb', 'local', 'x', '', 'c', 't', 1, NULL, 'a', 'operator', 'n', 'n', 'running', 'h', NULL, NULL)")
        .unwrap();
    for (what, values) in [
        (
            "a running row with an outcome",
            "('jkb', 'local', 'x', '', 'c', 't', 1, 'pass', 'a', 'operator', 'n', 'n', 'running', NULL, NULL, NULL)",
        ),
        (
            "a finished row without one",
            "('jkb', 'local', 'x', '', 'c', 't', 1, NULL, 'a', 'operator', 'n', 'n', 'finished', NULL, NULL, NULL)",
        ),
        (
            "a running CI row",
            "('jkb', 'ci', 'x', '', 'c', NULL, 1, NULL, 'a', 'operator', 'n', 'n', 'running', NULL, 'https://u', 3)",
        ),
        (
            "a key hash on a finished row",
            "('jkb', 'local', 'x', '', 'c', 't', 1, 'pass', 'a', 'operator', 'n', 'n', 'finished', 'h', NULL, NULL)",
        ),
        (
            "an unknown state",
            "('jkb', 'local', 'x', '', 'c', 't', 1, NULL, 'a', 'operator', 'n', 'n', 'pending', NULL, NULL, NULL)",
        ),
    ] {
        assert!(insert(values).is_err(), "{what}");
    }
}

#[derive(Debug, Clone)]
enum Step {
    /// Allocate a run started `n` hours ago.
    Allocate(u8),
    /// Fill the `n`th allocation (mod the count) with a pass or a failure.
    Fill(u8, bool),
    /// Record a whole run started `n` hours ago, passing or failing.
    Record(u8, bool),
    /// Run the sweep.
    Sweep,
}

fn arb_step() -> impl Strategy<Value = Step> {
    prop_oneof![
        (0u8..30).prop_map(Step::Allocate),
        (any::<u8>(), any::<bool>()).prop_map(|(n, p)| Step::Fill(n, p)),
        (0u8..30, any::<bool>()).prop_map(|(n, p)| Step::Record(n, p)),
        Just(Step::Sweep),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    /// Whatever the order of allocations, fills, sweeps and late records, `reusable` decides by the
    /// finished row that started last (ties to the higher id).
    #[test]
    fn reuse_follows_the_finished_run_that_started_last(steps in prop::collection::vec(arb_step(), 0..10)) {
        let db = Db::open_in_memory().unwrap();
        let mut allocated: Vec<(i64, String)> = Vec::new();
        // (started_at, id, passed) of every finished row.
        let mut finished: Vec<(String, i64, bool)> = Vec::new();
        let tail = |pass: bool| {
            let mut t = pass_tail();
            if !pass {
                t.outcome = CheckOutcome::Fail;
                t.exit_code = Some(1);
            }
            t
        };
        for step in steps {
            match step {
                Step::Allocate(h) => {
                    let at = ago(u64::from(h) * HOUR + 1000);
                    allocated.push(alloc(&db, head_at(&at)));
                }
                Step::Fill(n, pass) => {
                    if allocated.is_empty() {
                        continue;
                    }
                    let (id, key) = allocated[usize::from(n) % allocated.len()].clone();
                    if fill(&db, id, &key, tail(pass), FinishedVia::Post).is_ok() {
                        let StoredRun::Finished(run) = stored_of(&db, id) else { panic!() };
                        finished.push((run.report.started_at, id, pass));
                    }
                }
                Step::Record(h, pass) => {
                    let mut r = local(if pass { CheckOutcome::Pass } else { CheckOutcome::Fail });
                    r.started_at = ago(u64::from(h) * HOUR + 1000);
                    let id = put(&db, r.clone(), RecorderRole::Implementer).unwrap();
                    finished.push((r.started_at, id, pass));
                }
                Step::Sweep => {
                    db.write_txn("t", |c, m| abandon_expired(c, m)).unwrap();
                }
            }
        }
        let newest = finished.iter().max_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
        let got = verdict(&db, T1, CMD, "", Some(B1));
        match newest {
            None => prop_assert_eq!(reason(&got), Some(RerunReason::NoRun)),
            Some((_, id, pass)) => {
                let picked = match &got {
                    Reuse::Reusable { run, .. } => run.id,
                    Reuse::Rerun { newest, .. } => newest.as_ref().unwrap().id,
                };
                prop_assert_eq!(picked, *id);
                prop_assert_eq!(matches!(got, Reuse::Reusable { .. }), *pass);
            }
        }
    }
}

// ---- landing_pass --------------------------------------------------------------------------------

/// A run that vouches for a landing of `C1`: every clause of [`super::landing_refusal`] satisfied.
fn vouching() -> CheckRunReport {
    CheckRunReport {
        scope: Some(vec![step("rustfmt (check)", StepStatus::Pass, None)]),
        ..local(CheckOutcome::Pass)
    }
}

fn pass_of(db: &Db, head: &str) -> Option<i64> {
    let head = head.to_owned();
    db.read(move |c| super::landing_pass(c, "jkb", &head))
        .unwrap()
        .map(|r| r.id)
}

fn why_not(db: &Db, head: &str) -> Option<String> {
    let head = head.to_owned();
    db.read(move |c| super::no_landing_pass(c, "jkb", &head))
        .unwrap()
}

#[test]
fn a_landing_pass_is_the_newest_passing_clean_fast_tier_run_of_exactly_the_head() {
    let db = Db::open_in_memory().unwrap();
    assert_eq!(pass_of(&db, C1), None);
    assert!(why_not(&db, C1).unwrap().contains("no check run"));
    let older = put(&db, vouching(), RecorderRole::Implementer).unwrap();
    assert_eq!(pass_of(&db, C1), Some(older));
    assert_eq!(why_not(&db, C1), None);
    // The newest qualifying row wins; an env prefix before check.sh is read through.
    let newer = put(
        &db,
        CheckRunReport {
            command: "env CARGO_TARGET_DIR=/p ./scripts/check.sh --fast --base fleet/next".into(),
            started_at: "2026-12-21T09:33:29.789Z".into(),
            ..vouching()
        },
        RecorderRole::Reviewer,
    )
    .unwrap();
    assert_eq!(pass_of(&db, C1), Some(newer));
    // A later run that fails a clause does not hide the qualifying one.
    put(
        &db,
        CheckRunReport {
            started_at: "2026-12-22T09:33:29.789Z".into(),
            ..local(CheckOutcome::Fail)
        },
        RecorderRole::Implementer,
    )
    .unwrap();
    assert_eq!(pass_of(&db, C1), Some(newer));
    // Upper-case is the same commit; another commit is not.
    assert_eq!(pass_of(&db, &C1.to_ascii_uppercase()), Some(newer));
    assert_eq!(pass_of(&db, C2), None);
    // Every role but the coordinator's vouches.
    for role in [
        RecorderRole::Operator,
        RecorderRole::Implementer,
        RecorderRole::Reviewer,
        RecorderRole::LandRunner,
    ] {
        let db = Db::open_in_memory().unwrap();
        let id = put(&db, vouching(), role).unwrap();
        assert_eq!(pass_of(&db, C1), Some(id), "{role:?}");
    }
}

/// Each clause alone: a fresh database holding one row that satisfies every clause but one.
#[test]
fn a_run_failing_any_one_clause_does_not_vouch_for_a_landing() {
    let mut cases: Vec<(&str, CheckRunReport, RecorderRole)> = vec![
        (
            "ran on commit",
            CheckRunReport {
                commit_sha: C2.into(),
                ..vouching()
            },
            RecorderRole::Implementer,
        ),
        (
            "recorded by a coordinator",
            vouching(),
            RecorderRole::Coordinator,
        ),
        (
            "not clean",
            CheckRunReport {
                clean: false,
                ..vouching()
            },
            RecorderRole::Implementer,
        ),
        (
            "did not pass",
            CheckRunReport {
                scope: vouching().scope,
                ..local(CheckOutcome::Fail)
            },
            RecorderRole::Implementer,
        ),
        (
            "no exit 0",
            CheckRunReport {
                exit_code: None,
                ..vouching()
            },
            RecorderRole::Implementer,
        ),
        (
            "no base",
            CheckRunReport {
                base: None,
                ..vouching()
            },
            RecorderRole::Implementer,
        ),
        (
            "no scope",
            CheckRunReport {
                scope: None,
                ..vouching()
            },
            RecorderRole::Implementer,
        ),
    ];
    for command in [
        "./scripts/check.sh --base main",
        "./scripts/test.sh --fast",
        "sh -c './scripts/check.sh --fast && true'",
        "./scripts/check.sh \"--fast\"",
    ] {
        let report = CheckRunReport {
            command: command.into(),
            ..vouching()
        };
        cases.push(("fast tier", report, RecorderRole::Implementer));
    }
    for (why, report, role) in cases {
        let db = Db::open_in_memory().unwrap();
        put(&db, report.clone(), role).unwrap();
        assert_eq!(pass_of(&db, C1), None, "{why}: {report:?}");
        if report.commit_sha == C1 {
            let said = why_not(&db, C1).unwrap();
            assert!(said.contains(why), "{why}: {said}");
        }
    }
    // A CI job on the head never vouches.
    let db = Db::open_in_memory().unwrap();
    put(
        &db,
        ci(CheckOutcome::Pass, "https://ci/job/1"),
        RecorderRole::Operator,
    )
    .unwrap();
    assert_eq!(pass_of(&db, C1), None);
    assert!(why_not(&db, C1).unwrap().contains("CI job"));
}

#[test]
fn a_running_or_abandoned_run_does_not_vouch_for_a_landing() {
    let db = Db::open_in_memory().unwrap();
    alloc(&db, head_at(&ago(0)));
    assert_eq!(pass_of(&db, C1), None);
    assert!(why_not(&db, C1).unwrap().contains("running"));
    let db = Db::open_in_memory().unwrap();
    alloc(&db, head_at(&ago(25 * HOUR)));
    db.write_txn("t", |c, m| abandon_expired(c, m)).unwrap();
    assert_eq!(pass_of(&db, C1), None);
    assert!(why_not(&db, C1).unwrap().contains("abandoned"));
    // Filled with a pass and a scope, the same allocation vouches.
    let db = Db::open_in_memory().unwrap();
    let (id, key) = alloc(&db, head_at(&ago(0)));
    let tail = CheckRunTail {
        scope: Some(vec![step("rustfmt (check)", StepStatus::Pass, None)]),
        ..pass_tail()
    };
    fill(&db, id, &key, tail, FinishedVia::Post).unwrap();
    assert_eq!(pass_of(&db, C1), Some(id));
}

/// Every `.rs`, `.sh` and `.sql` file under `path`, skipping build output.
fn walk_sources(path: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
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
        walk_sources(&p, out);
    }
}

/// A local row decides exactly one thing on a landing path: a `recorded` landing (the operator's
/// ruling of 2027-01-01, which retired "a local row is advisory"). Pinned here, for the Rust: the
/// one read of the record on a landing path is [`super::landing_pass`] and its refusal,
/// [`super::no_landing_pass`], both called from `crates/jkb-api/src/land.rs`, whose qualifying
/// clauses are this module's and are tested above. Every other file on a landing path names no read
/// of the record (its core module, its table, its read ops or its row type): the landing carries
/// only the chosen run's id and base, as `check_run`, a field. Only this module (and its
/// migrations) names the table (`only_the_check_run_module_names_its_table`), so every check-run
/// read goes through `check_run`. CI's verdict on a staging branch reaches a landing path only
/// through `staging`, which reads CI rows alone (a local row never reddens or verifies a branch,
/// pinned there by `a_local_check_run_on_a_post_neither_reddens_nor_verifies`). It lives in this
/// crate because the fast tier tests it on every change, and it walks every crate; `jkb-api`'s
/// `no_landing_script_reads_a_check_run` is the scripts half.
#[test]
fn no_landing_crate_reads_a_check_run() {
    let crates = crate::crates_scan();
    let landing = [
        "jkb-land",
        "jkb-land-host",
        "jkb-land-trust",
        "jkb-api/src/land.rs",
        "jkb-api/src/land",
        "jkb-api/src/review_gate.rs",
        "jkb-api/src/sessions.rs",
        "jkb-core/src/exec/land.rs",
        "jkb-core/src/exec/land",
        "jkb-core/src/reviews.rs",
        "jkb-cli/src/land_cli.rs",
        "jkb-cli/src/session.rs",
        "jkb-cli/src/staging.rs",
        "jkb-cli/src/exec_cli/land_runner.rs",
        "jkb-cli/src/exec_cli/land_runner",
    ];
    let mut files = Vec::new();
    for p in landing {
        let path = crates.join(p);
        assert!(
            path.exists(),
            "crates/{p} is gone: update this list to where landing lives now"
        );
        walk_sources(&path, &mut files);
    }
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
    let reader = crates.join("jkb-api/src/land.rs");
    let mut read_seen = [false; 2];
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
}

/// The half of `no_landing_crate_reads_a_check_run` that keeps every read of the record going
/// through this module: only it (and its migrations) names the table.
#[test]
fn only_the_check_run_module_names_its_table() {
    let crates = crate::crates_scan();
    let mut all = Vec::new();
    walk_sources(&crates, &mut all);
    for f in &all {
        let rel = format!(
            "crates/{}",
            f.strip_prefix(&crates).unwrap_or(f).to_string_lossy()
        );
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
