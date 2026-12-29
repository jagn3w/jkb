use jkb_api::ci_poll::{CommitCi, WatchView};
use jkb_core::ci_ledger::{CiRun, RunSeen};
use jkb_core::staging::CiVerdict;

use super::{judge, lines, Decision};

const OPENED: u64 = 1_000_000;

fn state(verdict: CiVerdict, polled: Option<i64>, settled: Option<i64>) -> CommitCi {
    CommitCi {
        repo: "r".into(),
        commit: "1".repeat(40),
        verdict,
        polled_at: polled,
        settled_at: settled,
        runs: vec![CiRun {
            seen: RunSeen {
                run_id: 7,
                attempt: 1,
                workflow: Some("CI".into()),
                event: Some("push".into()),
                status: "completed".into(),
                conclusion: Some("success".into()),
                reason: None,
            },
            jobs_complete: true,
            seen_at: 1,
        }],
        jobs: Vec::new(),
        watch: Some(WatchView {
            open: true,
            opened_at: OPENED,
            expires_at: OPENED + 7_200_000,
            ..WatchView::default()
        }),
        rate_limited_until: None,
        poll_error: None,
        token_warning: None,
    }
}

fn closed(mut s: CommitCi, why: &str) -> CommitCi {
    if let Some(w) = s.watch.as_mut() {
        w.open = false;
        w.closed = Some(why.to_owned());
    }
    s
}

const AFTER: i64 = 1_000_001;
const AT: i64 = 1_000_000;
const BEFORE: i64 = 999_999;

/// Green only when both the last poll and the settle are later than the wait's own open.
#[test]
fn green_is_accepted_only_from_a_poll_and_a_settle_after_the_open() {
    use CiVerdict::Green;
    assert_eq!(
        judge(&state(Green, Some(AFTER), Some(AFTER)), OPENED),
        Decision::Green
    );
    for (polled, settled) in [
        (Some(AFTER), Some(AT)),
        (Some(AFTER), Some(BEFORE)),
        (Some(AFTER), None),
        (Some(AT), Some(AFTER)),
        (Some(BEFORE), Some(AFTER)),
        (None, Some(AFTER)),
        (None, None),
    ] {
        assert_eq!(
            judge(&state(Green, polled, settled), OPENED),
            Decision::Keep,
            "{polled:?} {settled:?}"
        );
    }
    // A settle from before the open, on a watch that has since closed, is never green either.
    let stale = closed(
        state(Green, Some(AFTER), Some(BEFORE)),
        crate::ci_poll::CLOSED_SETTLED,
    );
    assert!(matches!(judge(&stale, OPENED), Decision::Unknown(_)));
}

/// Red only from a poll after the open: an earlier attempt's red is not this wait's answer.
#[test]
fn red_is_taken_only_from_a_poll_after_the_open() {
    let mut red = state(CiVerdict::Red, Some(AFTER), None);
    red.runs[0].seen.conclusion = Some("failure".into());
    assert!(matches!(judge(&red, OPENED), Decision::Red(why) if why.contains("no failing job")));
    red.polled_at = Some(BEFORE);
    assert_eq!(judge(&red, OPENED), Decision::Keep);
}

/// A recorded failing job `command` (`CI/<name>`) of run 7, id `id`.
fn failed_job(id: u64, command: &str) -> jkb_types::check::CheckRun {
    serde_json::from_value(serde_json::json!({
        "id": id, "repo": "r", "source": "ci", "command": command, "cwd": "",
        "commit_sha": "1".repeat(40), "clean": true, "outcome": "fail",
        "url": format!("https://github.com/o/r/actions/runs/7/job/{id}"), "run_id": 7,
        "run_attempt": 1, "started_at": "2026-12-20T09:33:29.000Z", "recorder": "ci-poll",
        "recorder_role": "operator", "recorded_at": "2026-12-20T09:33:29.000Z",
    }))
    .unwrap()
}

/// A red run 7 whose job set is not complete, with one failing job (`CI/test`) recorded.
fn partly_recorded_red() -> CommitCi {
    let mut red = state(CiVerdict::Red, Some(AFTER), None);
    red.runs[0].seen.conclusion = Some("failure".into());
    red.runs[0].jobs_complete = false;
    red.jobs.push(failed_job(1, "CI/test"));
    red
}

/// A red run whose job set is not complete is not reported while more may be recorded, even with a
/// failing job recorded: its other failing jobs may still be waiting for their excerpts.
#[test]
fn red_waits_until_every_failing_job_is_recorded() {
    let mut red = state(CiVerdict::Red, Some(AFTER), None);
    red.runs[0].seen.conclusion = Some("failure".into());
    red.runs[0].jobs_complete = false;
    assert_eq!(judge(&red, OPENED), Decision::Keep);
    assert_eq!(judge(&partly_recorded_red(), OPENED), Decision::Keep);
}

/// A red run whose job set is final — its watch closed, gone, or its jobs capped — is reported with
/// what was recorded, and the gap is named.
#[test]
fn a_final_red_run_is_red_and_names_its_gap() {
    let why = |d: Decision| match d {
        Decision::Red(why) => why,
        other => panic!("{other:?}"),
    };
    let closed_red = why(judge(&closed(partly_recorded_red(), "expired"), OPENED));
    assert!(closed_red.contains("CI/test"), "{closed_red}");
    assert!(
        closed_red.contains("CI #7: not every failing job recorded (expired)"),
        "{closed_red}"
    );
    let mut gone = partly_recorded_red();
    gone.watch = None;
    let gone = why(judge(&gone, OPENED));
    assert!(
        gone.contains("CI/test") && gone.contains("the daemon restarted"),
        "{gone}"
    );
    let mut capped = partly_recorded_red();
    if let Some(w) = capped.watch.as_mut() {
        w.jobs_capped = vec![(7, 1)];
    }
    let capped = why(judge(&capped, OPENED));
    assert!(
        capped.contains("CI/test") && capped.contains("more than 1000 jobs"),
        "{capped}"
    );
    // Another run's cap, or an earlier attempt's of this run, does not make this one final.
    for cap in [(8, 1), (7, 2)] {
        let mut other = partly_recorded_red();
        if let Some(w) = other.watch.as_mut() {
            w.jobs_capped = vec![cap];
        }
        if cap.1 == 2 {
            other.runs[0].seen.attempt = 3;
        }
        assert_eq!(judge(&other, OPENED), Decision::Keep, "{cap:?}");
    }
}

/// A closed watch over a red run with no failing job recorded is red, naming the run: waiting
/// cannot help it, and an unknown would hide the red.
#[test]
fn a_final_red_run_with_nothing_recorded_is_red() {
    let mut red = state(CiVerdict::Red, Some(AFTER), None);
    red.runs[0].seen.conclusion = Some("failure".into());
    red.runs[0].jobs_complete = false;
    match judge(&closed(red, "expired"), OPENED) {
        Decision::Red(why) => {
            assert!(why.contains("no failing job recorded"), "{why}");
            assert!(why.contains("CI #7 completed/failure"), "{why}");
        }
        other => panic!("{other:?}"),
    }
}

/// A complete red run names every failing job, and no gap.
#[test]
fn a_complete_red_run_names_every_failing_job() {
    let mut red = state(CiVerdict::Red, Some(AFTER), None);
    red.runs[0].seen.conclusion = Some("failure".into());
    red.jobs.push(failed_job(1, "CI/test"));
    red.jobs.push(failed_job(2, "CI/lint"));
    match judge(&red, OPENED) {
        Decision::Red(why) => {
            assert!(why.contains("CI/test") && why.contains("CI/lint"), "{why}");
            assert!(!why.contains("not every failing job"), "{why}");
        }
        other => panic!("{other:?}"),
    }
}

/// Unknown once nothing more will come: no watch (a restart), or one closed without a decision.
#[test]
fn a_gone_or_closed_watch_without_a_decision_is_unknown() {
    let mut gone = state(CiVerdict::Unknown, Some(AFTER), None);
    gone.watch = None;
    assert!(matches!(judge(&gone, OPENED), Decision::Unknown(why) if why.contains("restarted")));
    for why in ["no CI ran", "expired", "moved: re-pin"] {
        let s = closed(state(CiVerdict::Unknown, Some(AFTER), None), why);
        assert_eq!(judge(&s, OPENED), Decision::Unknown(why.to_owned()));
    }
    let mut cancelled = closed(
        state(CiVerdict::Unknown, Some(AFTER), Some(AFTER)),
        crate::ci_poll::CLOSED_SETTLED,
    );
    cancelled.runs[0].seen.conclusion = Some("cancelled".into());
    assert!(
        matches!(judge(&cancelled, OPENED), Decision::Unknown(why) if why.contains("cancelled"))
    );
    assert_eq!(
        judge(&state(CiVerdict::Unknown, Some(AFTER), None), OPENED),
        Decision::Keep
    );
}

#[test]
fn show_says_the_verdict_and_the_watch() {
    let out = lines(&state(CiVerdict::Green, Some(AFTER), Some(AFTER))).join("\n");
    assert!(out.contains("CI green"), "{out}");
    assert!(out.contains("CI #7 completed/success"), "{out}");
    assert!(out.contains("watched until"), "{out}");
}
