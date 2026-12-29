//! The attest hook's bounded retry of a daemon call that failed for a reason that may pass within
//! seconds. Both of the hook's `PreToolUse` questions go through [`call`]: a Bash call's
//! `attest.mint` (`rbac_cli::ticket_the_call`) and a file edit's `attest.may_edit`
//! ([`crate::edit_hook::decide`]). They are asked of the same daemon, over the same client, and the
//! same stall drops both, so they wait it out on one schedule.

use jkb_api::{ApiError, ErrorCode, Response};
use std::time::{Duration, Instant};

/// The pauses before each retry of a hook call that failed for a reason that may pass: three more
/// attempts, about 0.25 s, 0.5 s and 1 s apart. A daemon that is down — no connection, or the down
/// marker's short-circuit — is not retried at all ([`transient`]).
///
/// Measured 2026-12-23 from `~/.jkb/logs/attest-hook.log` (22–23 December): every mint failure was
/// the hook client's whole-request deadline ([`crate::notify::TOTAL`], 1 s) running out after it
/// connected — "operation timed out" with no connect error under it — and the one retry made at
/// once after it failed again in 44 of 54 calls. A stall that outlasts the attempt usually outlasts
/// an immediate second one, so the retries are spread over the next few seconds, each a fresh
/// connection with the same 1 s deadline. From inside the agent's sandbox (through its proxy, which
/// the hook does not use) about 2,300 requests of `jkb serve` that touch no database saw the same
/// shape: answered ones p99 0.3–0.6 s under build load, and 1 in 100–200 never answered at all,
/// whether given 5 s or 30 s. The same stall refused an `Edit` on 2026-12-23
/// (`attest.may_edit … operation timed out`) when that question had one attempt.
///
/// **Bounded:** at most `(1 + PAUSES.len())` attempts of [`crate::notify::TOTAL`] each, plus the
/// pauses — 5.75 s — inside the 10 s `PreToolUse` timeout the dev container's managed settings give
/// this hook, for Bash and for the file-writing tools alike
/// (`the_retries_fit_inside_each_hooks_timeout`). Past it each caller does what it did with one
/// attempt: the mint lets the call go out without a ticket, the edit check refuses the edit.
pub const PAUSES: [Duration; 3] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
];

/// How the hook waits out a pause before it asks again ([`PAUSES`]): the thread's own sleep, or a
/// test's stand-in.
#[derive(Debug, Clone, Copy)]
pub struct Pause(pub fn(Duration));

impl Default for Pause {
    fn default() -> Self {
        Self(std::thread::sleep)
    }
}

/// Whether a failed hook call may pass within seconds, and is worth asking again: jkb serve `busy`,
/// or `unavailable` because it was slow to answer. A daemon that is DOWN is not: no connection
/// could be made, or one was not tried because the client's down marker says it failed moments ago
/// (`ApiError::daemon_down`). Every retry would then be refused by that marker without touching the
/// network, and pausing for them only made each call wait while jkb serve was stopped. A refusal
/// (any other code) is the daemon's answer, and is final.
#[must_use]
pub fn transient(e: &ApiError) -> bool {
    !e.daemon_down && matches!(e.code, ErrorCode::Busy | ErrorCode::Unavailable)
}

/// `attempt`, made again after each of [`PAUSES`] while it fails [`transient`]ly, and its last
/// answer: the first that is not a transient failure, or the last attempt's failure when every one
/// failed. No pause follows the last attempt. Each failed attempt that is retried, an answer that
/// came only on a retry, and a last attempt that failed transiently too are pushed to `failures` under
/// `op`, with their timings, so the log says how long a stall lasted, not only that one began. (The
/// last failure's message is the caller's to log.)
///
/// `attempt` must be safe to repeat: an attempt the client gave up on may still have reached the
/// daemon.
pub fn call(
    op: &str,
    pause: Pause,
    failures: &mut Vec<String>,
    mut attempt: impl FnMut() -> Result<Response, ApiError>,
) -> Result<Response, ApiError> {
    let started = Instant::now();
    let mut pauses = PAUSES.iter();
    let mut attempts = 0_usize;
    let answer = loop {
        let this = Instant::now();
        attempts += 1;
        match attempt() {
            Err(e) if transient(&e) => {
                let Some(wait) = pauses.next() else {
                    failures.push(format!(
                        "{op}: gave up on attempt {attempts}, which failed after {} ms, {} ms after \
                         the first began",
                        this.elapsed().as_millis(),
                        started.elapsed().as_millis()
                    ));
                    break Err(e);
                };
                failures.push(format!(
                    "{op} (tried again, attempt {attempts} failed after {} ms): {}",
                    this.elapsed().as_millis(),
                    e.message
                ));
                (pause.0)(*wait);
            }
            other => break other,
        }
    };
    if attempts > 1 && answer.is_ok() {
        failures.push(format!(
            "{op}: answered on attempt {attempts}, {} ms after the first began",
            started.elapsed().as_millis()
        ));
    }
    answer
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{call, Pause, PAUSES};
    use jkb_api::{ApiError, ErrorCode, Response};
    use serde_json::Value;
    use std::cell::RefCell;
    use std::time::Duration;

    thread_local! {
        /// The pauses [`no_sleep`] was asked for, on this test's thread.
        static PAUSED: RefCell<Vec<Duration>> = const { RefCell::new(Vec::new()) };
    }

    /// A [`Pause`] that records the pause instead of sleeping it.
    fn no_sleep(d: Duration) {
        PAUSED.with(|p| p.borrow_mut().push(d));
    }

    /// A [`Pause`] that records instead of sleeping, its record cleared: read it with [`paused`].
    pub(crate) fn recording() -> Pause {
        PAUSED.with(|p| p.borrow_mut().clear());
        Pause(no_sleep)
    }

    /// The pauses taken on this thread since [`recording`].
    pub(crate) fn paused() -> Vec<Duration> {
        PAUSED.with(|p| p.borrow().clone())
    }

    /// What [`call`] made of attempts `answers` answered, in order: its answer, how many attempts it
    /// made, what it logged, and the pauses it took.
    fn through(
        answers: Vec<Result<Response, ApiError>>,
    ) -> (
        Result<Response, ApiError>,
        usize,
        Vec<String>,
        Vec<Duration>,
    ) {
        let pause = recording();
        let mut answers = answers.into_iter();
        let mut made = 0;
        let mut failures = Vec::new();
        let answer = call("op.x", pause, &mut failures, || {
            made += 1;
            answers.next().expect("asked once too often")
        });
        (answer, made, failures, paused())
    }

    fn answered() -> Response {
        Response::Ticket { token: "t".into() }
    }

    fn err(code: ErrorCode) -> Result<Response, ApiError> {
        Err(ApiError::with_code(code, "why"))
    }

    #[test]
    fn a_transient_failure_is_tried_again_after_each_pause_and_no_more() {
        let attempts = PAUSES.len() + 1;
        for code in [ErrorCode::Busy, ErrorCode::Unavailable] {
            let (answer, made, failures, paused) = through(vec![err(code), Ok(answered())]);
            assert!(answer.is_ok(), "{code:?}");
            assert_eq!((made, paused.as_slice()), (2, &PAUSES[..1]), "{code:?}");
            assert_eq!(failures.len(), 2, "{failures:?}");
            assert!(
                failures[0].starts_with("op.x (tried again, attempt 1 failed after"),
                "{failures:?}"
            );
            assert!(
                failures[1].starts_with("op.x: answered on attempt 2"),
                "{failures:?}"
            );

            let (answer, made, failures, paused) =
                through((0..attempts).map(|_| err(code)).collect());
            assert!(answer.is_err(), "{code:?}");
            assert_eq!(made, attempts, "no more than the pauses allow: {code:?}");
            assert_eq!(paused, PAUSES, "no pause after the last attempt: {code:?}");
            // Each retried attempt, and the last one's timing; its message is the caller's to report.
            assert_eq!(failures.len(), attempts, "{failures:?}");
            assert!(
                failures[attempts - 1].starts_with(&format!(
                    "op.x: gave up on attempt {attempts}, which failed after"
                )),
                "{failures:?}"
            );
        }
    }

    #[test]
    fn a_refusal_or_a_daemon_that_is_down_is_not_retried() {
        let (answer, made, failures, paused) =
            through(vec![err(ErrorCode::Unauthorized), Ok(answered())]);
        assert!(answer.is_err());
        assert_eq!(made, 1);
        assert!(paused.is_empty() && failures.is_empty(), "{failures:?}");

        let down = || Err(ApiError::daemon_down("connection refused"));
        let (answer, made, _, paused) = through(vec![down(), Ok(answered())]);
        assert!(answer.is_err());
        assert_eq!(made, 1, "a daemon that is down is not retried");
        assert!(paused.is_empty(), "{paused:?}");

        let (answer, made, _, paused) =
            through(vec![err(ErrorCode::Unavailable), down(), Ok(answered())]);
        assert!(answer.is_err());
        assert_eq!((made, paused.as_slice()), (2, &PAUSES[..1]));

        let (answer, made, failures, paused) = through(vec![Ok(answered())]);
        assert!(answer.is_ok());
        assert_eq!(made, 1);
        assert!(paused.is_empty() && failures.is_empty(), "{failures:?}");
    }

    /// The retries are bounded by arithmetic: every attempt is held to the hook client's whole
    /// request deadline, so the worst case is the attempts times that deadline plus the pauses. It
    /// must leave room — for the hook's start-up and its other work — inside the `PreToolUse` timeout
    /// the dev container's managed settings give the attest hook, both for Bash (past it Claude Code
    /// runs the call without the hook, and no ticket) and for the file-writing tools (past it the
    /// edit check's answer is lost).
    #[test]
    fn the_retries_fit_inside_each_hooks_timeout() {
        let path = crate::manifest_dir().join("../../.container/managed-settings.json");
        let settings: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let attest_timeouts = |covers: &dyn Fn(&str) -> bool| -> Vec<u64> {
            settings["hooks"]["PreToolUse"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["matcher"].as_str().is_some_and(covers))
                .flat_map(|m| m["hooks"].as_array().unwrap().iter())
                .filter(|h| {
                    h["command"]
                        .as_str()
                        .is_some_and(|c| c.ends_with("jkb attest hook"))
                })
                .map(|h| {
                    h["timeout"]
                        .as_u64()
                        .expect("the attest hook names its timeout")
                })
                .collect()
        };
        let bash = attest_timeouts(&|m| m == "Bash");
        let edits = attest_timeouts(&|m| {
            let tools: Vec<&str> = m.split('|').collect();
            crate::edit_hook::TOOLS.iter().all(|t| tools.contains(t))
        });
        assert_eq!(bash.len(), 1, "one Bash PreToolUse attest hook: {bash:?}");
        assert_eq!(
            edits.len(),
            1,
            "one PreToolUse attest hook for every file-writing tool: {edits:?}"
        );
        let attempts = u32::try_from(PAUSES.len() + 1).unwrap();
        let worst = crate::notify::TOTAL * attempts + PAUSES.iter().sum::<Duration>();
        let margin = Duration::from_secs(3);
        for (what, secs) in [("Bash", bash[0]), ("file edits", edits[0])] {
            let timeout = Duration::from_secs(secs);
            assert!(
                worst + margin <= timeout,
                "the retries may take {worst:?}, leaving under {margin:?} of the {what} hook's \
                 {timeout:?}"
            );
        }
    }
}
