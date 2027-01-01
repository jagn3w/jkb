use jkb_types::check::{CheckOutcome, CheckRunReport, CheckSource, RecorderRole};
use jkb_types::{Gate, ItemId, SessionGate};
use rusqlite::params;

use super::{
    ci_state, job_area, landing_gate, refuse_unverified_if_red, touches_ci_only, CiState, Requester,
};
use crate::location::{set_facet, FACET_REPO};
use crate::task::{create, NewTask};
use crate::workflow::store::Actor;
use crate::Db;

const S: &str = "0b9a3c1e-2d4f-4a6b-8c7d-9e0f1a2b3c4d";
const BR: &str = "fleet/x";
const AT: &str = "2026-12-20T09:33:29.789Z";

fn sha(n: u32) -> String {
    format!("{n:040x}")
}

fn db() -> Db {
    Db::open_in_memory().unwrap()
}

fn task(db: &Db, uid: &str, repo: &str) -> ItemId {
    let (uid, repo) = (uid.to_owned(), repo.to_owned());
    db.write_txn("t", move |c, m| {
        let id = create(
            c,
            m,
            &NewTask::new(uid, "t", crate::task::Under::inbox_of("t")),
        )?;
        set_facet(c, m, id, FACET_REPO, &repo)?;
        Ok(id)
    })
    .unwrap()
}

/// A landing row onto `BR` for `id`: head `n`, post `post` (or none), tier `gate`.
fn landed(db: &Db, id: ItemId, n: u32, post: Option<u32>, gate: Option<&str>) {
    let (head, post, gate) = (sha(n), post.map(sha), gate.map(str::to_owned));
    // As `transition` writes a tier: `recorded` is `fast` in V047's column, itself in `gate_tier`.
    let legacy = gate
        .as_deref()
        .map(|g| if g == "recorded" { "fast" } else { g })
        .map(str::to_owned);
    db.write_txn("t", move |c, m| {
        c.execute(
            "INSERT INTO task_transitions (txn_id, item_id, at, event, from_status, to_status,
                 branch, onto, ref_commit, post, gate, gate_secs, gate_tier)
             VALUES (?1, ?2, ?3, 'observed_landed', 'in_progress', 'done', 'w', ?4, ?5, ?6, ?7, 60,
                 ?8)",
            params![m.txn_id, id.get(), AT, BR, head, post, legacy, gate],
        )?;
        Ok(())
    })
    .unwrap();
}

/// A CI job row of run `run` (attempt `attempt`) on `commit`, with its own page.
fn job_row(
    db: &Db,
    commit: u32,
    run: u64,
    attempt: u32,
    job: &str,
    outcome: CheckOutcome,
    started_at: &str,
) -> i64 {
    let r = CheckRunReport {
        repo: "jkb".into(),
        source: CheckSource::Ci,
        command: format!("CI/{job}"),
        cwd: String::new(),
        commit_sha: sha(commit),
        tree: None,
        base: None,
        clean: true,
        outcome,
        exit_code: None,
        duration_ms: None,
        steps: None,
        scope: None,
        excerpt: (outcome == CheckOutcome::Fail).then(|| "boom".to_owned()),
        url: Some(format!(
            "https://ci/{commit}/{run}/{job}/attempt/{attempt}/{started_at}"
        )),
        forge: Some("github".into()),
        artifacts: None,
        run_id: Some(run),
        run_attempt: Some(attempt),
        task: None,
        started_at: started_at.into(),
    };
    db.write_txn("t", move |c, m| {
        crate::check_run::record(c, m, &r, "operator", RecorderRole::Operator)
    })
    .unwrap()
}

/// Record run `run` of `commit` as the poller would: status, conclusion, whether its job set is
/// complete.
fn run_row(
    db: &Db,
    commit: u32,
    run: u64,
    attempt: u32,
    status: &str,
    conclusion: Option<&str>,
    complete: bool,
) {
    let seen = crate::ci_ledger::RunSeen {
        run_id: run,
        attempt,
        workflow: Some("CI".into()),
        event: Some("push".into()),
        status: status.into(),
        conclusion: conclusion.map(Into::into),
        reason: None,
    };
    db.write_txn("ci-poll", move |c, m| {
        crate::ci_ledger::observe_run(c, m, "jkb", &sha(commit), &seen, 1)?;
        crate::ci_ledger::set_jobs_complete(c, m, "jkb", &sha(commit), run, attempt, complete)?;
        Ok(())
    })
    .unwrap();
}

fn settle(db: &Db, commit: u32) {
    db.write_txn("ci-poll", move |c, m| {
        crate::ci_ledger::settle(c, m, "jkb", &sha(commit), 5)
    })
    .unwrap();
}

/// Bring run `run`'s row in line with its job rows, as a finished poll would, and settle `commit`:
/// completed, `failure` when a latest-attempt row failed, `cancelled` when one was cancelled, else
/// `success`; its job set complete.
fn finish_run(db: &Db, commit: u32, run: u64, attempt: u32) {
    let rows = db
        .read(move |c| {
            crate::check_run::show(
                c,
                "jkb",
                &[crate::check_run::Selector::Commit(&sha(commit))],
            )
        })
        .unwrap();
    let latest = super::latest_attempts(&rows);
    let of_run = || latest.iter().filter(|r| r.report.run_id == Some(run));
    let conclusion = if of_run().any(|r| r.report.outcome == CheckOutcome::Fail) {
        "failure"
    } else if of_run().any(|r| r.report.outcome == CheckOutcome::Cancelled) {
        "cancelled"
    } else {
        "success"
    };
    run_row(
        db,
        commit,
        run,
        attempt,
        "completed",
        Some(conclusion),
        true,
    );
    settle(db, commit);
}

/// One CI job of run `commit` (the run id is the commit's number) on `commit`, with its run then
/// finished and the commit settled.
fn ci(db: &Db, commit: u32, job: &str, outcome: CheckOutcome) -> i64 {
    let id = job_row(db, commit, u64::from(commit), 1, job, outcome, AT);
    finish_run(db, commit, u64::from(commit), 1);
    id
}

fn verdict(db: &Db, commit: u32) -> super::CiVerdict {
    db.read(move |c| super::verdict_of(c, "jkb", &sha(commit)))
        .unwrap()
}

fn state(db: &Db) -> CiState {
    db.read(|c| ci_state(c, "jkb", BR)).unwrap()
}

/// Five landings, one task each, posts 1001..1005, all fast.
fn five(db: &Db) {
    for n in 1..=5 {
        let id = task(db, &format!("task:t{n}"), "jkb");
        landed(db, id, n, Some(1000 + n), Some("fast"));
    }
}

#[test]
fn landing_gate_truth_table() {
    let db = db();
    let ci_session = "11111111-2d4f-4a6b-8c7d-9e0f1a2b3c4d";
    let local_session = "22222222-2d4f-4a6b-8c7d-9e0f1a2b3c4d";
    db.write_txn("t", |c, m| {
        crate::session_gate::set(c, m, ci_session, SessionGate::Ci, &Actor::operator())?;
        crate::session_gate::set(c, m, local_session, SessionGate::Local, &Actor::operator())
    })
    .unwrap();
    let ask = |r: Requester<'static>, asked: Option<Gate>| {
        db.read(move |c| landing_gate(c, r, asked))
            .map_err(|e| e.to_string())
    };
    let ci_r = Requester::Session(ci_session);
    let local_r = Requester::Session(local_session);
    let none_r = Requester::Session(S);
    // Session (ci, local, none) x asked (fast, full, none), not the operator.
    assert_eq!(ask(ci_r, Some(Gate::Fast)), Ok(Gate::Fast));
    assert_eq!(ask(ci_r, Some(Gate::Full)), Ok(Gate::Full));
    assert_eq!(ask(ci_r, None), Ok(Gate::Fast));
    assert!(ask(local_r, Some(Gate::Fast))
        .unwrap_err()
        .contains("refused"));
    assert_eq!(ask(local_r, Some(Gate::Full)), Ok(Gate::Full));
    assert_eq!(ask(local_r, None), Ok(Gate::Full));
    assert!(ask(none_r, Some(Gate::Fast))
        .unwrap_err()
        .contains("refused"));
    assert_eq!(ask(none_r, Some(Gate::Full)), Ok(Gate::Full));
    assert_eq!(ask(none_r, None), Ok(Gate::Full));
    assert!(ask(Requester::Nobody, Some(Gate::Fast)).is_err());
    assert_eq!(ask(Requester::Nobody, None), Ok(Gate::Full));
    // The operator: fast when asked, full otherwise.
    assert_eq!(ask(Requester::Operator, Some(Gate::Fast)), Ok(Gate::Fast));
    assert_eq!(ask(Requester::Operator, Some(Gate::Full)), Ok(Gate::Full));
    assert_eq!(ask(Requester::Operator, None), Ok(Gate::Full));
    // Recorded is granted exactly where fast is, and never chosen when nothing is asked.
    assert_eq!(ask(ci_r, Some(Gate::Recorded)), Ok(Gate::Recorded));
    assert_eq!(
        ask(Requester::Operator, Some(Gate::Recorded)),
        Ok(Gate::Recorded)
    );
    for r in [local_r, none_r, Requester::Nobody] {
        let e = ask(r, Some(Gate::Recorded)).unwrap_err();
        assert!(e.contains("a recorded landing gate is refused"), "{e}");
    }
}

#[test]
fn a_green_post_verifies_every_landing_up_to_it() {
    let db = db();
    five(&db);
    ci(&db, 1003, "check", CheckOutcome::Pass);
    ci(&db, 1003, "ui", CheckOutcome::Pass);
    let s = state(&db);
    assert_eq!(s.landings.len(), 5);
    assert_eq!(s.verified_through, Some(3));
    let verified: Vec<bool> = s.landings.iter().map(|l| l.verified).collect();
    assert_eq!(verified, [true, true, true, false, false]);
    assert!(s.red.is_none());
    assert_eq!(s.unverified().len(), 2);
    assert_eq!(s.landings[0].tasks, ["task:t1"]);
    assert_eq!(s.landings[0].gate_secs, Some(60));
}

#[test]
fn a_ci_row_for_a_commit_no_landing_produced_verifies_nothing() {
    let db = db();
    five(&db);
    ci(&db, 4242, "check", CheckOutcome::Pass);
    ci(&db, 3, "check", CheckOutcome::Pass); // a head, not a post
    let s = state(&db);
    assert_eq!(s.verified_through, None);
    assert!(s.landings.iter().all(|l| !l.verified));
}

/// A LOCAL row is advisory and never reaches a landing: a failing local check run on a landing's
/// post neither reddens the branch nor verifies it, and a passing one verifies nothing.
#[test]
fn a_local_check_run_on_a_post_neither_reddens_nor_verifies() {
    let db = db();
    five(&db);
    for (commit, outcome) in [(1003, CheckOutcome::Fail), (1004, CheckOutcome::Pass)] {
        let r = CheckRunReport {
            repo: "jkb".into(),
            source: CheckSource::Local,
            command: "./scripts/check.sh --fast".into(),
            cwd: String::new(),
            commit_sha: sha(commit),
            tree: Some(sha(9)),
            base: None,
            clean: true,
            outcome,
            exit_code: Some(i32::from(outcome == CheckOutcome::Fail)),
            duration_ms: Some(5),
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
        };
        db.write_txn("t", move |c, m| {
            crate::check_run::record(c, m, &r, "operator", RecorderRole::Operator)
        })
        .unwrap();
    }
    let s = state(&db);
    assert!(s.red.is_none());
    assert_eq!(s.verified_through, None);
    db.read(|c| refuse_unverified_if_red(c, "jkb", BR, Gate::Fast))
        .unwrap();
}

#[test]
fn a_failing_job_makes_the_branch_red_and_pauses_fast_landings_only() {
    let db = db();
    five(&db);
    ci(&db, 1002, "check", CheckOutcome::Pass);
    ci(&db, 1005, "check", CheckOutcome::Pass);
    ci(&db, 1005, "ui", CheckOutcome::Fail);
    let s = state(&db);
    let red = s.red.as_ref().expect("red");
    assert_eq!(red.seq, 5);
    assert_eq!(red.post, sha(1005));
    assert_eq!(red.failing.len(), 1);
    assert_eq!(red.failing[0].report.command, "CI/ui");
    assert_eq!(s.verified_through, Some(2));
    let fast = db.read(|c| refuse_unverified_if_red(c, "jkb", BR, Gate::Fast));
    assert!(fast.unwrap_err().to_string().contains("is red"));
    // A recorded landing runs no gate at all: paused like a fast one.
    let recorded = db.read(|c| refuse_unverified_if_red(c, "jkb", BR, Gate::Recorded));
    assert!(recorded.unwrap_err().to_string().contains("is red"));
    db.read(|c| refuse_unverified_if_red(c, "jkb", BR, Gate::Full))
        .unwrap();
    // Another staging branch is unaffected.
    db.read(|c| refuse_unverified_if_red(c, "jkb", "fleet/other", Gate::Fast))
        .unwrap();
}

#[test]
fn a_later_local_full_landing_leaves_it_red_and_a_green_post_or_a_waiver_clears_it() {
    let db = db();
    five(&db);
    let failed = ci(&db, 1005, "check", CheckOutcome::Fail);
    let fix = task(&db, "task:fix", "jkb");
    landed(&db, fix, 6, Some(1006), Some("full"));
    assert_eq!(state(&db).red.map(|r| r.seq), Some(5));
    // A waiver clears it.
    db.write_txn("t", move |c, m| {
        crate::check_run::waive(c, m, failed, "operator", false)
    })
    .unwrap();
    let s = state(&db);
    assert!(s.red.is_none());
    assert_eq!(s.verified_through, Some(5));
    // Take the waiver back: red again; then a green later post clears it.
    db.write_txn("t", move |c, m| {
        crate::check_run::waive(c, m, failed, "operator", true)
    })
    .unwrap();
    assert!(state(&db).red.is_some());
    ci(&db, 1006, "check", CheckOutcome::Pass);
    let s = state(&db);
    assert!(s.red.is_none());
    assert_eq!(s.verified_through, Some(6));
}

#[test]
fn a_pending_or_cancelled_job_set_neither_greens_nor_reds() {
    let db = db();
    five(&db);
    ci(&db, 1004, "check", CheckOutcome::Cancelled);
    let s = state(&db);
    assert!(s.red.is_none());
    assert_eq!(s.verified_through, None);
    // A red older post stays decisive behind an undecided newer one.
    ci(&db, 1003, "check", CheckOutcome::Fail);
    assert_eq!(state(&db).red.map(|r| r.seq), Some(3));
}

#[test]
fn an_old_landing_without_a_tier_reads_as_full_and_tasks_of_one_graft_group() {
    let db = db();
    let a = task(&db, "task:a", "jkb");
    let b = task(&db, "task:b", "jkb");
    let other = task(&db, "task:o", "elsewhere");
    landed(&db, a, 1, None, None);
    landed(&db, a, 2, Some(1002), Some("fast"));
    landed(&db, b, 2, Some(1002), Some("fast"));
    landed(&db, other, 9, Some(1009), Some("fast"));
    let s = state(&db);
    assert_eq!(s.landings.len(), 2, "{s:?}");
    assert_eq!(s.landings[0].gate, Gate::Full);
    assert_eq!(s.landings[0].post, None);
    assert_eq!(s.landings[1].tasks, ["task:a", "task:b"]);
}

#[test]
fn suspects_are_the_unverified_fast_landings_oldest_first_with_their_area() {
    let db = db();
    for (n, gate) in [
        (1, "fast"),
        (2, "fast"),
        (3, "full"),
        (4, "fast"),
        (5, "fast"),
    ] {
        let id = task(&db, &format!("task:t{n}"), "jkb");
        landed(&db, id, n, Some(1000 + n), Some(gate));
    }
    ci(&db, 1001, "check", CheckOutcome::Pass);
    ci(&db, 1004, "ui", CheckOutcome::Fail);
    let s = state(&db);
    let changed = |l: &super::LandingRow| match l.seq {
        2 => Some(vec!["ui/src/app.ts".to_owned()]),
        4 => Some(vec!["crates/jkb-core/src/lib.rs".to_owned()]),
        _ => None,
    };
    let sus = s.suspects(changed);
    let seqs: Vec<u32> = sus.iter().map(|x| x.landing.seq).collect();
    assert_eq!(seqs, [2, 4], "fast, unverified, up to the red post");
    assert_eq!(sus[0].in_area, Some(true));
    assert_eq!(sus[1].in_area, Some(false));
    // A non-area job matches any change.
    assert_eq!(job_area("CI/check"), None);
    assert_eq!(job_area("CI/ui"), Some("ui/"));
    assert_eq!(job_area("CI/container"), Some(".container/"));
    assert!(touches_ci_only(&[".container/Dockerfile".to_owned()]));
    assert!(!touches_ci_only(&["docs/x.md".to_owned()]));
}

#[test]
fn a_recorded_landing_is_a_suspect_like_a_fast_one() {
    let db = db();
    for (n, gate) in [(1, "full"), (2, "recorded"), (3, "full"), (4, "fast")] {
        let id = task(&db, &format!("task:t{n}"), "jkb");
        landed(&db, id, n, Some(1000 + n), Some(gate));
    }
    ci(&db, 1004, "check", CheckOutcome::Fail);
    let s = state(&db);
    assert_eq!(s.landings[1].gate, Gate::Recorded);
    let seqs: Vec<u32> = s.suspects(|_| None).iter().map(|x| x.landing.seq).collect();
    assert_eq!(
        seqs,
        [2, 4],
        "the landings that ran less than the full gate"
    );
}

/// A CI row for `commit`'s job `job` in run `commit`, attempt `attempt`: its own page, started
/// `attempt` minutes in; the run then finished on its newest attempt so far.
fn ci_attempt(db: &Db, commit: u32, job: &str, attempt: u32, outcome: CheckOutcome) -> i64 {
    let at = format!("2026-12-20T10:{attempt:02}:00.000Z");
    let id = job_row(
        db,
        commit,
        u64::from(commit),
        attempt.max(1),
        job,
        outcome,
        &at,
    );
    finish_run(db, commit, u64::from(commit), attempt.max(1));
    id
}

/// A re-run of a failed job is a new attempt with its own page, so a new row: the latest attempt of
/// each job speaks, and a passing re-run clears the red the first attempt left. A failing re-run
/// after a passing one reddens it again, whatever order the rows were recorded in.
#[test]
fn a_passing_re_run_of_a_failed_job_clears_red() {
    let db = db();
    five(&db);
    ci_attempt(&db, 1005, "check", 1, CheckOutcome::Fail);
    ci_attempt(&db, 1005, "ui", 1, CheckOutcome::Pass);
    assert_eq!(state(&db).red.map(|r| r.seq), Some(5));
    ci_attempt(&db, 1005, "check", 2, CheckOutcome::Pass);
    let s = state(&db);
    assert!(s.red.is_none(), "{s:?}");
    assert_eq!(s.verified_through, Some(5));
    db.read(|c| refuse_unverified_if_red(c, "jkb", BR, Gate::Fast))
        .unwrap();
    // Attempt 3 fails; attempt 0 (an earlier start, recorded last) passing does not hide it.
    ci_attempt(&db, 1005, "check", 3, CheckOutcome::Fail);
    ci_attempt(&db, 1005, "check", 0, CheckOutcome::Pass);
    let red = state(&db).red.expect("red again");
    assert_eq!(red.failing.len(), 1);
    assert_eq!(red.failing[0].report.run_attempt, Some(3));
}

/// Record `id`'s landing onto `BR` as `jkb task landed` does: through the transition writer, the
/// task first put in progress so the landing moves it.
fn land_through_transitions(
    db: &Db,
    id: ItemId,
    head: u32,
    post: u32,
) -> std::result::Result<(), String> {
    let labels = crate::transition::Labels {
        branch: Some("w".into()),
        onto: Some(BR.into()),
        ref_commit: Some(sha(head)),
        gate: Some(Gate::Fast),
        post: Some(sha(post)),
        ..crate::transition::Labels::default()
    };
    db.write_txn("t", move |c, m| {
        crate::task::set_status(c, m, id, jkb_types::TaskStatus::InProgress)?;
        let facts = crate::lifecycle::TaskFacts {
            landed_elsewhere: jkb_fsm::Fact::Yes,
            ..crate::task::observe(c, id)?
        };
        let out = crate::transition::perform(
            c,
            m,
            id,
            &facts,
            crate::lifecycle::TaskEvent::ObservedLanded,
            &labels,
        )?;
        crate::transition::observed(c, m, id, &facts, &out, &labels)?;
        Ok(())
    })
    .map_err(|e| e.to_string())
}

/// The post is the recorder's word, and the ledger is advisory (the forge's required checks guard
/// main): a landing naming an earlier landing's post is recorded like any other, and the newest
/// decided post then speaks for the branch. Pinned so nobody re-adds the post-validity rules, which
/// three review rounds showed cannot make red unforgeable.
#[test]
fn a_landing_naming_an_earlier_landing_s_post_is_recorded() {
    let db = db();
    five(&db);
    ci(&db, 1002, "check", CheckOutcome::Pass);
    ci(&db, 1005, "check", CheckOutcome::Fail);
    let again = task(&db, "task:again", "jkb");
    land_through_transitions(&db, again, 6, 1002).unwrap();
    let s = state(&db);
    assert_eq!(s.landings.len(), 6);
    assert_eq!(s.verified_through, Some(6), "{s:?}");
    assert!(s.red.is_none());
}

/// A newer post CI has not answered for decides nothing: the branch stays red behind it.
#[test]
fn a_newer_pending_post_leaves_the_branch_red() {
    let db = db();
    five(&db);
    ci(&db, 1004, "check", CheckOutcome::Fail);
    let s = state(&db);
    assert_eq!(s.red.as_ref().map(|r| r.seq), Some(4), "{s:?}");
    assert_eq!(s.unverified().len(), 5);
}

/// A graft that added nothing records the previous landing's post again, and CI's rows on it speak
/// for both landings.
#[test]
fn a_graft_that_added_nothing_shares_the_previous_landing_s_ci() {
    let db = db();
    five(&db);
    ci(&db, 1005, "check", CheckOutcome::Pass);
    let again = task(&db, "task:again", "jkb");
    landed(&db, again, 6, Some(1005), Some("fast"));
    let s = state(&db);
    assert_eq!(s.landings.len(), 6);
    assert_eq!(s.verified_through, Some(6), "{s:?}");
}

fn waive(db: &Db, id: i64) {
    db.write_txn("t", move |c, m| {
        crate::check_run::waive(c, m, id, "operator", false)
    })
    .unwrap();
}

const PUSH: u64 = 11;
const PR: u64 = 12;

/// M1: two red runs of one workflow on one head, a push run failing `CI/test` and a pull request
/// run failing `CI/lint`. A waiver is judged per run: only `lint` waived stays red; both waived is
/// green; and waiving the push run's `test` never waives the PR run's `test`.
#[test]
fn waivers_are_judged_per_run() {
    let db = db();
    let push_test = job_row(&db, 1, PUSH, 1, "test", CheckOutcome::Fail, AT);
    let pr_lint = job_row(&db, 1, PR, 1, "lint", CheckOutcome::Fail, AT);
    run_row(&db, 1, PUSH, 1, "completed", Some("failure"), true);
    run_row(&db, 1, PR, 1, "completed", Some("failure"), true);
    settle(&db, 1);
    assert_eq!(verdict(&db, 1), super::CiVerdict::Red);
    waive(&db, pr_lint);
    assert_eq!(verdict(&db, 1), super::CiVerdict::Red, "only lint waived");
    waive(&db, push_test);
    assert_eq!(verdict(&db, 1), super::CiVerdict::Green, "both waived");

    // The same job name in two runs: the push run's waiver does not cover the PR run's row.
    let db = super::tests::db();
    let push_test = job_row(&db, 2, PUSH, 1, "test", CheckOutcome::Fail, AT);
    job_row(&db, 2, PR, 1, "test", CheckOutcome::Fail, AT);
    run_row(&db, 2, PUSH, 1, "completed", Some("failure"), true);
    run_row(&db, 2, PR, 1, "completed", Some("failure"), true);
    settle(&db, 2);
    waive(&db, push_test);
    assert_eq!(verdict(&db, 2), super::CiVerdict::Red);

    // A red run with no failing row of its own is not waived by another run's waived row.
    let db = super::tests::db();
    let pr_lint = job_row(&db, 13, PR, 1, "lint", CheckOutcome::Fail, AT);
    run_row(&db, 13, PR, 1, "completed", Some("failure"), true);
    run_row(&db, 13, PUSH, 1, "completed", Some("failure"), true);
    settle(&db, 13);
    waive(&db, pr_lint);
    assert_eq!(verdict(&db, 13), super::CiVerdict::Red);
}

/// A re-run attempt within one run supersedes only that run's rows: the PR run's failing `test`
/// still stands when the push run's `test` passes on its second attempt.
#[test]
fn a_re_run_supersedes_only_its_own_run_s_rows() {
    let db = db();
    job_row(&db, 3, PUSH, 1, "test", CheckOutcome::Fail, AT);
    job_row(&db, 3, PR, 1, "test", CheckOutcome::Fail, AT);
    run_row(&db, 3, PR, 1, "completed", Some("failure"), true);
    job_row(
        &db,
        3,
        PUSH,
        2,
        "test",
        CheckOutcome::Pass,
        "2026-12-20T10:05:00.000Z",
    );
    run_row(&db, 3, PUSH, 2, "completed", Some("success"), true);
    settle(&db, 3);
    assert_eq!(verdict(&db, 3), super::CiVerdict::Red);
    let rows = db
        .read(|c| crate::check_run::show(c, "jkb", &[crate::check_run::Selector::Commit(&sha(3))]))
        .unwrap();
    let latest = super::latest_attempts(&rows);
    assert_eq!(latest.len(), 2, "one per (run, job)");
    assert!(latest
        .iter()
        .any(|r| r.report.run_id == Some(PUSH) && r.report.outcome == CheckOutcome::Pass));
    assert!(latest
        .iter()
        .any(|r| r.report.run_id == Some(PR) && r.report.outcome == CheckOutcome::Fail));
}

/// Waivers are never vacuous: a `startup_failure` or `timed_out` run with no failing row stays red,
/// and so does a red run whose job set is incomplete although every row it has is waived.
#[test]
fn a_waiver_is_never_vacuous() {
    for conclusion in ["startup_failure", "timed_out"] {
        let db = db();
        run_row(&db, 4, PUSH, 1, "completed", Some(conclusion), true);
        settle(&db, 4);
        assert_eq!(verdict(&db, 4), super::CiVerdict::Red, "{conclusion}");
    }
    let db = db();
    let row = job_row(&db, 4, PUSH, 1, "test", CheckOutcome::Fail, AT);
    run_row(&db, 4, PUSH, 1, "completed", Some("failure"), false);
    settle(&db, 4);
    waive(&db, row);
    assert_eq!(verdict(&db, 4), super::CiVerdict::Red, "incomplete fetch");
    // The red's reason names a run with no failing row.
    let db = super::tests::db();
    let id = task(&db, "task:s", "jkb");
    landed(&db, id, 1, Some(4), Some("fast"));
    run_row(&db, 4, PUSH, 1, "completed", Some("startup_failure"), true);
    let red = state(&db).red.expect("red");
    assert!(super::red_reason(BR, &red).contains("CI (startup_failure)"));
}

/// A run that cannot be accounted for makes the commit unknown, never green, and does not vanish:
/// its row stays until a later poll accounts for the same run id.
#[test]
fn an_unaccountable_run_makes_the_commit_unknown() {
    let db = db();
    job_row(&db, 5, PUSH, 1, "test", CheckOutcome::Pass, AT);
    run_row(&db, 5, PUSH, 1, "completed", Some("success"), true);
    let foreign = crate::ci_ledger::RunSeen {
        run_id: 99,
        attempt: 1,
        workflow: Some("CI".into()),
        event: Some("push".into()),
        status: crate::ci_ledger::UNACCOUNTABLE.into(),
        conclusion: None,
        reason: Some("its repository id is not the pinned one".into()),
    };
    db.write_txn("ci-poll", move |c, m| {
        crate::ci_ledger::observe_run(c, m, "jkb", &sha(5), &foreign, 2)
    })
    .unwrap();
    settle(&db, 5);
    assert_eq!(verdict(&db, 5), super::CiVerdict::Unknown);
    // Marking its jobs complete does nothing for an unaccountable run.
    let marked = db
        .write_txn("ci-poll", |c, m| {
            crate::ci_ledger::set_jobs_complete(c, m, "jkb", &sha(5), 99, 1, true)
        })
        .unwrap();
    assert!(!marked);
    let runs = db
        .read(|c| crate::ci_ledger::runs(c, "jkb", &sha(5)))
        .unwrap();
    assert_eq!(runs.len(), 2, "never silently dropped");
    // A later poll that accounts for run 99 clears it.
    run_row(&db, 5, 99, 1, "completed", Some("success"), true);
    assert_eq!(verdict(&db, 5), super::CiVerdict::Green);
}

/// The other run sets: green beside `action_required`, a cancelled run with no jobs or a run still
/// going is not green; beside `startup_failure` it is red; green but unsettled is unknown; no run is
/// unknown.
#[test]
fn other_run_sets() {
    use super::CiVerdict::{Green, Red, Unknown};
    let case = |other: Option<(&str, Option<&str>)>, settled: bool| {
        let db = db();
        job_row(&db, 6, PUSH, 1, "test", CheckOutcome::Pass, AT);
        run_row(&db, 6, PUSH, 1, "completed", Some("success"), true);
        if let Some((status, conclusion)) = other {
            run_row(&db, 6, PR, 1, status, conclusion, true);
        }
        if settled {
            settle(&db, 6);
        }
        verdict(&db, 6)
    };
    assert_eq!(case(None, true), Green);
    assert_eq!(case(None, false), Unknown, "green but not settled");
    assert_eq!(
        case(Some(("completed", Some("action_required"))), true),
        Unknown
    );
    assert_eq!(
        case(Some(("completed", Some("startup_failure"))), true),
        Red
    );
    assert_eq!(case(Some(("completed", Some("cancelled"))), true), Unknown);
    assert_eq!(case(Some(("completed", Some("stale"))), true), Unknown);
    assert_eq!(case(Some(("completed", None)), true), Unknown);
    assert_eq!(case(Some(("queued", None)), true), Unknown, "a late run");
    assert_eq!(case(Some(("completed", Some("skipped"))), true), Green);
    assert_eq!(case(Some(("completed", Some("neutral"))), true), Green);
    // No run at all, settled or not.
    let db = db();
    settle(&db, 7);
    assert_eq!(verdict(&db, 7), Unknown);
}

/// A new attempt of a run resets its job set: the jobs fetched for attempt 1 do not complete
/// attempt 2, so a waived failure of attempt 2 is not valid until its jobs are fetched again.
#[test]
fn a_new_attempt_resets_jobs_complete() {
    let db = db();
    run_row(&db, 8, PUSH, 1, "completed", Some("failure"), true);
    let seen = crate::ci_ledger::RunSeen {
        run_id: PUSH,
        attempt: 2,
        workflow: Some("CI".into()),
        event: Some("push".into()),
        status: "completed".into(),
        conclusion: Some("failure".into()),
        reason: None,
    };
    db.write_txn("ci-poll", move |c, m| {
        crate::ci_ledger::observe_run(c, m, "jkb", &sha(8), &seen, 3)
    })
    .unwrap();
    let runs = db
        .read(|c| crate::ci_ledger::runs(c, "jkb", &sha(8)))
        .unwrap();
    assert_eq!(runs[0].seen.attempt, 2);
    assert!(!runs[0].jobs_complete, "{runs:?}");
    // An older attempt answered late changes nothing.
    run_row(&db, 8, PUSH, 1, "completed", Some("success"), true);
    let runs = db
        .read(|c| crate::ci_ledger::runs(c, "jkb", &sha(8)))
        .unwrap();
    assert_eq!(runs[0].seen.attempt, 2);
    assert_eq!(runs[0].seen.conclusion.as_deref(), Some("failure"));
}

/// Every watch open clears the settle first, so a green from before it is not green after it.
#[test]
fn clearing_the_settle_takes_green_away() {
    let db = db();
    ci(&db, 9, "test", CheckOutcome::Pass);
    assert_eq!(verdict(&db, 9), super::CiVerdict::Green);
    db.write_txn("ci-poll", |c, m| {
        crate::ci_ledger::clear_settle(c, m, "jkb", &sha(9))
    })
    .unwrap();
    assert_eq!(verdict(&db, 9), super::CiVerdict::Unknown);
    let commit = db
        .read(|c| crate::ci_ledger::commit(c, "jkb", &sha(9)))
        .unwrap();
    assert_eq!(commit.settled_at, None);
}

/// Undo cannot revert a verdict: a bare undo reaches past the ledger's entries to the user's last
/// real change, and naming a ledger transaction refuses it by name.
#[test]
fn undo_passes_over_the_ci_ledger_and_refuses_it_by_name() {
    let db = db();
    let id = task(&db, "task:u", "jkb");
    ci(&db, 10, "test", CheckOutcome::Pass);
    let ledger_txn: i64 = db
        .read(|c| {
            Ok(c.query_row(
                "SELECT MAX(txn_id) FROM changelog WHERE entity_type = 'ci_commits'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    db.write_txn("t", crate::undo::undo_last).unwrap();
    assert!(
        db.read(move |c| crate::item::get_many(c, &[id]))
            .unwrap()
            .is_empty(),
        "the bare undo did not reach the user's last real change"
    );
    assert_eq!(
        verdict(&db, 10),
        super::CiVerdict::Green,
        "the verdict stands"
    );
    let e = db
        .write_txn("t", move |c, m| crate::undo::undo(c, m, ledger_txn))
        .unwrap_err();
    assert!(e.to_string().contains("ci_commits"), "{e}");
    let runs_txn: i64 = db
        .read(|c| {
            Ok(c.query_row(
                "SELECT MAX(txn_id) FROM changelog WHERE entity_type = 'ci_runs'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let e = db
        .write_txn("t", move |c, m| crate::undo::undo(c, m, runs_txn))
        .unwrap_err();
    assert!(e.to_string().contains("ci_runs"), "{e}");
}

/// The landings read takes every `land` and `observed_landed` onto the branch, oldest first, and
/// nothing else: not another event onto it, nor a landing onto another branch. It searches the
/// partial index of landings, never scanning the transition log.
#[test]
fn the_landings_read_takes_only_landings_onto_the_branch_through_its_index() {
    let db = db();
    let a = task(&db, "task:a", "jkb");
    let b = task(&db, "task:b", "jkb");
    landed(&db, a, 1, Some(1001), Some("fast"));
    db.write_txn("t", move |c, m| {
        for (event, onto, head) in [
            ("start", BR, 2),
            ("land", "fleet/other", 3),
            ("land", BR, 4),
        ] {
            c.execute(
                "INSERT INTO task_transitions (txn_id, item_id, at, event, from_status, to_status,
                     branch, onto, ref_commit, post, gate, gate_secs)
                 VALUES (?1, ?2, ?3, ?4, 'open', 'in_progress', 'w', ?5, ?6, NULL, NULL, NULL)",
                params![m.txn_id, b.get(), AT, event, onto, sha(head)],
            )?;
        }
        Ok(())
    })
    .unwrap();
    let heads: Vec<Option<String>> = state(&db).landings.into_iter().map(|l| l.head).collect();
    assert_eq!(heads, [Some(sha(1)), Some(sha(4))]);
    let plan = db
        .read(|c| {
            let rows: Vec<String> = c
                .prepare(&format!("EXPLAIN QUERY PLAN {}", super::LANDINGS_ONTO_SQL))?
                .query_map([BR], |r| r.get::<_, String>(3))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
        .unwrap();
    assert_eq!(
        plan,
        ["SEARCH task_transitions USING INDEX idx_task_transitions_landings (onto=?)"],
        "the landings read no longer searches its index"
    );
}
