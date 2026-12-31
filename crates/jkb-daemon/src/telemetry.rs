//! What `jkb serve` records of its own timing, so a stall can be told apart from the transport's:
//! a line per op in a size-capped log, and a watchdog on its database threads.
//!
//! **Why it exists.** On 2026-12-23 `jkb serve` stopped answering `/v1/op` for about eight minutes,
//! alive (a `GET` was answered) and not restarted, and `serve.log` held no line at all for the half
//! hour around it. Nothing said whether the ops were queued for the writer, held by one long job,
//! refused before they ran, or never reached the process. This records each of those.
//!
//! - **The op log** ([`OpsLog`]): one line per request, written as it finishes (or is dropped, when
//!   its client hangs up first) — its arrival, the op's name, its outcome, the lane it was served on
//!   (`writer`, or a read lane's [`jkb_api::ReadLane::name`]), and where its time went. A read
//!   stopped past its lane's time budget ends `error read_timeout`.
//!   Written on a thread of its own through a bounded channel, so a request never waits on the disk;
//!   a line that does not fit in the channel is counted and the count logged with the next that does.
//! - **The watchdog** ([`Watchdog`]): every [`crate::server::ServeConfig::watch_every`] it looks at the
//!   [`jkb_core::activity::Activity`] of each of its database threads (the writer, the agent reader,
//!   the summary, board and history readers, and the control connection), and logs a job that has held one past
//!   [`crate::server::ServeConfig::stall_after`] — its label (the op's name) and how many jobs wait
//!   behind it — once, then a line when it clears. It also logs its own late wake-up: a watchdog that
//!   slept a quarter second and woke seconds later says the whole process was held up (suspended, or
//!   starved of CPU), which no line about one op can.
//!
//! **Names and timings only.** A line holds `&'static str` names compiled into this binary (an op's,
//! an error code's), numbers, and the stamp: never a token, a ticket, a request body or an argument.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use jkb_core::activity::Snapshot;

use crate::log::{self, RollingFile};

/// How many lines may wait for the op log's thread before more are dropped (and counted).
const QUEUE: usize = 4096;

/// The op log: lines handed to a thread that appends them to a [`RollingFile`].
#[derive(Clone)]
pub(crate) struct OpsLog {
    tx: SyncSender<String>,
    dropped: Arc<AtomicUsize>,
}

impl OpsLog {
    /// Start the thread writing `file`.
    ///
    /// # Errors
    /// The thread could not be started.
    pub(crate) fn start(mut file: RollingFile) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<String>(QUEUE);
        std::thread::Builder::new()
            .name("jkb-serve-ops-log".to_owned())
            .spawn(move || {
                // Ends when every sender is gone: the daemon's state, and every request's trace.
                while let Ok(line) = rx.recv() {
                    file.append(&line);
                }
            })?;
        Ok(Self {
            tx,
            dropped: Arc::default(),
        })
    }

    /// Hand `message` to the thread, stamped now. Never blocks.
    pub(crate) fn write(&self, message: &str) {
        self.write_at(SystemTime::now(), message);
    }

    /// Hand `message` to the thread, stamped `at`. Never blocks: a full queue drops it, and the next
    /// line that fits says how many were.
    pub(crate) fn write_at(&self, at: SystemTime, message: &str) {
        let dropped = self.dropped.swap(0, Ordering::Relaxed);
        let line = if dropped == 0 {
            log::format_line(at, std::process::id(), message)
        } else {
            log::format_line(
                at,
                std::process::id(),
                &format!("{message} (and {dropped} earlier lines dropped: the log fell behind)"),
            )
        };
        if let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) = self.tx.try_send(line) {
            self.dropped.fetch_add(dropped + 1, Ordering::Relaxed);
        }
    }
}

/// Microseconds as a field holds them: `u64`, saturating.
fn micros(d: Duration) -> u64 {
    u64::try_from(d.as_micros()).unwrap_or(u64::MAX)
}

/// Milliseconds, with one decimal, from microseconds.
fn ms(us: u64) -> String {
    format!("{}.{}", us / 1000, (us % 1000) / 100)
}

/// One request's record, filled in as it is served and written when it is dropped — when the request
/// finished, or its handler was dropped because its client went away. Shared with a keyed request's
/// spawned run, which can outlive its handler.
pub(crate) struct Trace {
    log: Option<OpsLog>,
    arrived: SystemTime,
    arrived_at: Instant,
    op: OnceLock<&'static str>,
    /// The connection the op was served on: `writer`, or its read lane's name.
    lane: OnceLock<&'static str>,
    outcome: OnceLock<String>,
    /// From arrival until the op began on its blocking thread, plus one, in µs; 0 until then.
    began: AtomicU64,
    /// The op's blocking calls, summed (µs).
    run: AtomicU64,
    /// The op's jobs' time in the writer's queue (µs).
    writer_wait: AtomicU64,
    /// The op's jobs' time in the reader's queue (µs).
    reader_wait: AtomicU64,
    /// The op's soft budget ([`jkb_api::Request::budget`]): none until said, and none for an op
    /// that may wait.
    budget: OnceLock<Option<Duration>>,
}

impl Trace {
    pub(crate) fn new(log: Option<OpsLog>) -> Arc<Self> {
        Arc::new(Self {
            log,
            arrived: SystemTime::now(),
            arrived_at: Instant::now(),
            op: OnceLock::new(),
            lane: OnceLock::new(),
            outcome: OnceLock::new(),
            began: AtomicU64::new(0),
            run: AtomicU64::new(0),
            writer_wait: AtomicU64::new(0),
            reader_wait: AtomicU64::new(0),
            budget: OnceLock::new(),
        })
    }

    /// The op this request is: a name compiled into the binary, never anything the request said.
    pub(crate) fn op(&self, name: &'static str) {
        let _ = self.op.set(name);
    }

    /// The op's soft budget ([`jkb_api::Request::budget`]): a line whose `run_ms` passes it ends
    /// `over_budget_ms <budget>`. The first said is kept.
    pub(crate) fn budget(&self, budget: Option<Duration>) {
        let _ = self.budget.set(budget);
    }

    /// The connection the op is served on: its read lane ([`jkb_api::Request::read_lane`]), or the
    /// writer for an op with none.
    pub(crate) fn lane(&self, lane: Option<jkb_api::ReadLane>) {
        let _ = self
            .lane
            .set(lane.map_or("writer", jkb_api::ReadLane::name));
    }

    /// How the request ended: `ok`, or `error <code>` — the code's name, never its message. The first
    /// said is kept.
    pub(crate) fn outcome(&self, code: Option<jkb_api::ErrorCode>) {
        let _ = self.outcome.get_or_init(|| match code {
            None => "ok".to_owned(),
            Some(code) => format!(
                "error {}",
                serde_json::to_value(code)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_else(|| "unknown".to_owned())
            ),
        });
    }

    /// The op began on its blocking thread, now.
    pub(crate) fn began(&self) {
        let _ = self.began.compare_exchange(
            0,
            micros(self.arrived_at.elapsed()).saturating_add(1),
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
    }

    /// One blocking call of the op: how long it ran, and how long its jobs queued.
    pub(crate) fn ran(&self, run: Duration, waited: jkb_core::activity::Waited) {
        self.run.fetch_add(micros(run), Ordering::Relaxed);
        self.writer_wait
            .fetch_add(micros(waited.writer), Ordering::Relaxed);
        self.reader_wait
            .fetch_add(micros(waited.reader), Ordering::Relaxed);
    }

    /// The line this trace is written as: names and timings, then ` over_budget_ms <budget>` when
    /// the op ran past its budget (the line is otherwise the same, so a reader of an older line
    /// parses it as before).
    fn line(&self) -> String {
        let began = self.began.load(Ordering::Relaxed);
        let queued = if began == 0 {
            "-".to_owned()
        } else {
            ms(began - 1)
        };
        let run = self.run.load(Ordering::Relaxed);
        let over = match self.budget.get().copied().flatten() {
            Some(budget) if run > micros(budget) => {
                format!(" over_budget_ms {}", budget.as_millis())
            }
            _ => String::new(),
        };
        format!(
            "op {} {} lane {} queued_ms {queued} writer_wait_ms {} reader_wait_ms {} run_ms {} \
             total_ms {}{over}",
            self.op.get().copied().unwrap_or("-"),
            self.outcome
                .get()
                .map_or("dropped (the client went away first)", String::as_str),
            self.lane.get().copied().unwrap_or("-"),
            ms(self.writer_wait.load(Ordering::Relaxed)),
            ms(self.reader_wait.load(Ordering::Relaxed)),
            ms(run),
            ms(micros(self.arrived_at.elapsed())),
        )
    }
}

impl Drop for Trace {
    fn drop(&mut self) {
        if let Some(log) = &self.log {
            // Stamped with its arrival, so it lines up with the client's line about the same call.
            log.write_at(self.arrived, &self.line());
        }
    }
}

/// How much of a slow statement's text a `slow_sql` line carries.
const SLOW_SQL_CHARS: usize = 300;

/// `text` with its whitespace collapsed to single spaces.
fn collapsed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The line a slow statement is logged as:
/// `slow_sql op <op> ms <ms> steps <vm> fullscan <fs> plan <line; line; …> sql <text>` — the op whose
/// job ran it, how long it ran, the virtual-machine and full-scan steps of that run (`fullscan` above
/// zero: it read something whole that no index narrowed), its query plan (`(unavailable)` when it
/// could not be read), and its prepared text (`?N` placeholders, never the values bound to them),
/// whitespace collapsed, its first [`SLOW_SQL_CHARS`] characters. The plan comes before the text,
/// which is the part cut short.
pub(crate) fn slow_sql_line(s: &jkb_core::SlowStatement<'_>) -> String {
    let text: String = collapsed(s.sql).chars().take(SLOW_SQL_CHARS).collect();
    let plan = if s.plan.is_empty() {
        "(unavailable)".to_owned()
    } else {
        s.plan
            .iter()
            .map(|l| collapsed(l))
            .collect::<Vec<_>>()
            .join("; ")
    };
    format!(
        "slow_sql op {} ms {} steps {} fullscan {} plan {plan} sql {text}",
        s.label,
        ms(micros(s.took)),
        s.vm_steps,
        s.fullscan_steps
    )
}

/// Log to `log` every statement on `db`'s connection that runs longer than `threshold`, under the
/// op whose job ran it ([`jkb_core::Db::on_slow_statement`]): a measurement only, which changes no
/// answer. A connection it cannot be installed on is said on stderr and served without it.
pub(crate) fn watch_slow_sql(db: &jkb_core::Db, threshold: Duration, ops: &OpsLog) {
    let ops = ops.clone();
    if let Err(e) = db.on_slow_statement(threshold, move |s| {
        ops.write(&slow_sql_line(s));
    }) {
        log::err(&format!(
            "jkb serve: no slow_sql lines for a connection: {e}"
        ));
    }
}

/// The `slow_sql` threshold `JKB_SLOW_SQL_MS` names, given its value: [`SLOW_SQL_DEFAULT_MS`] when
/// unset or not a number, none (the line off) at `0`.
#[must_use]
pub fn slow_sql_threshold(value: Option<&str>) -> Option<Duration> {
    let ms = value
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(SLOW_SQL_DEFAULT_MS);
    (ms > 0).then(|| Duration::from_millis(ms))
}

/// The `slow_sql` threshold when `JKB_SLOW_SQL_MS` names none: above every healthy op's p90 in the
/// 2026-12-25 op log, so the lines name only real offenders.
pub const SLOW_SQL_DEFAULT_MS: u64 = 250;

/// Which of the daemon's database threads a [`Watchdog`] watches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Thread {
    Writer,
    /// The agent reads' connection.
    Reader,
    /// The summary lane's (`session.summary`).
    Summary,
    /// The board lane's (`task.board`).
    Board,
    /// The history lane's (`timeline.*`, `trace.*`).
    History,
    /// The designs lane's (`design.list` with `review`).
    Designs,
    /// The daemon's own admission reads (the grants, a token's principal, the schema version).
    Control,
}

impl Thread {
    /// Every thread a watchdog watches, in the order [`crate::server`] snapshots them.
    pub(crate) const ALL: [Self; 7] = [
        Self::Writer,
        Self::Reader,
        Self::Summary,
        Self::Board,
        Self::History,
        Self::Designs,
        Self::Control,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::Writer => "writer",
            Self::Reader => "reader",
            Self::Summary => "summary",
            Self::Board => "board",
            Self::History => "history",
            Self::Designs => "designs",
            Self::Control => "control",
        }
    }
}

/// A stall being reported: which job, under which label, and how long it had run when last seen.
#[derive(Debug, Clone, Copy)]
struct Stall {
    job: u64,
    label: &'static str,
    busy_for: Duration,
    seen: Instant,
}

/// What a watchdog makes of one thread's snapshots: a line when a job has held it past `after`, once
/// for that job, and a line when it is let go.
#[derive(Debug)]
pub(crate) struct Watchdog {
    thread: Thread,
    after: Duration,
    stall: Option<Stall>,
}

impl Watchdog {
    pub(crate) const fn new(thread: Thread, after: Duration) -> Self {
        Self {
            thread,
            after,
            stall: None,
        }
    }

    /// The lines `snapshot`, taken `now`, calls for.
    pub(crate) fn observe(&mut self, snapshot: Snapshot, now: Instant) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(stall) = &mut self.stall {
            if snapshot.job == stall.job && snapshot.busy_for.is_some() {
                stall.busy_for = snapshot.busy_for.unwrap_or(stall.busy_for);
                stall.seen = now;
            } else {
                // Held at least as long as last seen; let go at some point since the last look.
                lines.push(format!(
                    "jkb serve: {} stall cleared after {:.1}-{:.1} s: {} let it go; {} waiting",
                    self.thread.name(),
                    stall.busy_for.as_secs_f64(),
                    (stall.busy_for + now.saturating_duration_since(stall.seen)).as_secs_f64(),
                    stall.label,
                    snapshot.queued
                ));
                self.stall = None;
            }
        }
        if let Some(busy_for) = snapshot.busy_for {
            if busy_for >= self.after && self.stall.is_none() {
                lines.push(format!(
                    "jkb serve: {} stalled: {} has held it for {:.1} s; {} waiting behind it",
                    self.thread.name(),
                    snapshot.label,
                    busy_for.as_secs_f64(),
                    snapshot.queued
                ));
                self.stall = Some(Stall {
                    job: snapshot.job,
                    label: snapshot.label,
                    busy_for,
                    seen: now,
                });
            }
        }
        lines
    }
}

/// How late a watchdog's wake-up must be to be reported: the whole process was held up.
pub(crate) const LATE_BY: Duration = Duration::from_secs(5);

/// The line for a watchdog that slept `slept` and woke `late` after it was due, if that is worth one.
pub(crate) fn late_wake(slept: Duration, late: Duration) -> Option<String> {
    (late >= LATE_BY).then(|| {
        format!(
            "jkb serve: the watchdog slept {} ms and woke {:.1} s late: the whole process was held \
             up (suspended, or starved of CPU)",
            slept.as_millis(),
            late.as_secs_f64()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(job: u64, busy_for: Option<u64>, label: &'static str, queued: usize) -> Snapshot {
        Snapshot {
            job,
            busy_for: busy_for.map(Duration::from_secs),
            label,
            queued,
        }
    }

    #[test]
    fn a_stall_is_reported_once_and_its_clearing_once() {
        let mut w = Watchdog::new(Thread::Writer, Duration::from_secs(5));
        let t0 = Instant::now();
        assert!(w.observe(snap(1, Some(1), "task.add", 0), t0).is_empty());
        let stalled = w.observe(snap(1, Some(6), "task.add", 3), t0);
        assert_eq!(
            stalled,
            ["jkb serve: writer stalled: task.add has held it for 6.0 s; 3 waiting behind it"]
        );
        assert!(w
            .observe(snap(1, Some(9), "task.add", 4), t0 + Duration::from_secs(3))
            .is_empty());
        let cleared = w.observe(snap(1, None, "task.add", 0), t0 + Duration::from_secs(4));
        assert_eq!(
            cleared,
            ["jkb serve: writer stall cleared after 9.0-10.0 s: task.add let it go; 0 waiting"]
        );
        assert!(w
            .observe(snap(1, None, "task.add", 0), t0 + Duration::from_secs(5))
            .is_empty());
    }

    #[test]
    fn a_new_job_stalling_right_after_another_is_its_own_stall() {
        let mut w = Watchdog::new(Thread::Reader, Duration::from_secs(5));
        let t0 = Instant::now();
        assert_eq!(w.observe(snap(1, Some(5), "kb.read", 0), t0).len(), 1);
        let lines = w.observe(
            snap(2, Some(7), "kb.search", 1),
            t0 + Duration::from_secs(7),
        );
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].starts_with("jkb serve: reader stall cleared"),
            "{lines:?}"
        );
        assert!(
            lines[1].contains("kb.search has held it for 7.0 s"),
            "{lines:?}"
        );
    }

    #[test]
    fn only_a_wake_seconds_late_is_reported() {
        assert_eq!(
            late_wake(Duration::from_millis(250), Duration::from_secs(1)),
            None
        );
        let line = late_wake(Duration::from_millis(250), Duration::from_secs(8)).unwrap();
        assert!(line.contains("woke 8.0 s late"), "{line}");
    }

    fn slow<'a>(
        label: &'static str,
        took_ms: u64,
        sql: &'a str,
        plan: &'a [String],
    ) -> jkb_core::SlowStatement<'a> {
        jkb_core::SlowStatement {
            label,
            sql,
            took: Duration::from_millis(took_ms),
            vm_steps: 120_004,
            fullscan_steps: 40_000,
            plan,
        }
    }

    #[test]
    fn a_slow_sql_line_collapses_and_caps_the_statement() {
        let plan = [
            "SCAN items".to_owned(),
            "USE TEMP B-TREE  FOR ORDER BY".to_owned(),
        ];
        let line = slow_sql_line(&slow(
            "session.summary",
            412,
            "SELECT id\n     FROM items\tWHERE id = ?1",
            &plan,
        ));
        assert_eq!(
            line,
            "slow_sql op session.summary ms 412.0 steps 120004 fullscan 40000 plan SCAN items; \
             USE TEMP B-TREE FOR ORDER BY sql SELECT id FROM items WHERE id = ?1"
        );
        let long = format!("SELECT {}", "x, ".repeat(400));
        let capped = slow_sql_line(&slow("task.board", 300, &long, &plan));
        let sql = capped.split_once(" sql ").unwrap().1;
        assert_eq!(sql.chars().count(), SLOW_SQL_CHARS, "{capped}");
        assert!(
            capped.contains(" plan SCAN items; "),
            "the plan is kept: {capped}"
        );
        let unplanned = slow_sql_line(&slow("task.board", 300, "SELECT 1", &[]));
        assert!(
            unplanned.contains(" plan (unavailable) sql SELECT 1"),
            "{unplanned}"
        );
    }

    #[test]
    fn the_slow_sql_threshold_defaults_and_zero_turns_it_off() {
        let default = Some(Duration::from_millis(SLOW_SQL_DEFAULT_MS));
        assert_eq!(slow_sql_threshold(None), default);
        assert_eq!(slow_sql_threshold(Some("not a number")), default);
        assert_eq!(
            slow_sql_threshold(Some(" 40 ")),
            Some(Duration::from_millis(40))
        );
        assert_eq!(slow_sql_threshold(Some("0")), None);
    }

    #[test]
    fn a_trace_line_holds_names_and_timings() {
        let t = Trace::new(None);
        assert!(t.line().starts_with("op - dropped"), "{}", t.line());
        t.op("task.show");
        t.began();
        t.ran(
            Duration::from_micros(2500),
            jkb_core::activity::Waited {
                writer: Duration::from_micros(1200),
                reader: Duration::ZERO,
            },
        );
        t.outcome(None);
        t.outcome(Some(jkb_api::ErrorCode::Busy));
        let line = t.line();
        let busy = Trace::new(None);
        busy.outcome(Some(jkb_api::ErrorCode::Busy));
        assert!(
            busy.line()
                .starts_with("op - error busy lane - queued_ms - "),
            "{}",
            busy.line()
        );
        assert!(
            line.starts_with("op task.show ok lane - queued_ms ")
                && line.contains(" writer_wait_ms 1.2 reader_wait_ms 0.0 run_ms 2.5 total_ms "),
            "{line}"
        );
        let summary = Trace::new(None);
        summary.op("session.summary");
        summary.lane(Some(jkb_api::ReadLane::Summary));
        summary.outcome(Some(jkb_api::ErrorCode::ReadTimeout));
        assert!(
            summary
                .line()
                .starts_with("op session.summary error read_timeout lane summary queued_ms "),
            "{}",
            summary.line()
        );
        let write = Trace::new(None);
        write.op("task.add");
        write.lane(None);
        write.outcome(None);
        assert!(
            write.line().starts_with("op task.add ok lane writer "),
            "{}",
            write.line()
        );
    }

    /// An op that ran past its budget says so at the end of its line, and one within it does not.
    #[test]
    fn an_op_over_its_budget_says_so() {
        let ran = |t: &Trace, us: u64| {
            t.ran(
                Duration::from_micros(us),
                jkb_core::activity::Waited {
                    writer: Duration::ZERO,
                    reader: Duration::ZERO,
                },
            );
        };
        let over = Trace::new(None);
        over.op("task.add");
        over.budget(Some(Duration::from_secs(1)));
        over.outcome(None);
        ran(&over, 1_500_000);
        let line = over.line();
        assert!(line.ends_with(" over_budget_ms 1000"), "{line}");
        assert!(line.contains(" run_ms 1500.0 total_ms "), "{line}");
        let within = Trace::new(None);
        within.op("task.add");
        within.budget(Some(Duration::from_secs(1)));
        ran(&within, 900_000);
        assert!(
            !within.line().contains("over_budget_ms"),
            "{}",
            within.line()
        );
        // No budget said: never over.
        let unsaid = Trace::new(None);
        ran(&unsaid, 90_000_000);
        assert!(
            !unsaid.line().contains("over_budget_ms"),
            "{}",
            unsaid.line()
        );
    }

    /// The budgets [`jkb_api::Request::budget`] gives: 1 s on the writer and the agent lane, 5 s on
    /// a heavy lane, and none for a long-poll, however long it waited.
    #[test]
    fn a_long_poll_has_no_budget() {
        use jkb_api::Request;
        let poll = Request::MqPoll {
            topic: "t".to_owned(),
            group: "g".to_owned(),
            max: 1,
            after: None,
        };
        assert_eq!(poll.budget(), None);
        let t = Trace::new(None);
        t.op(poll.op());
        t.budget(poll.budget());
        t.ran(
            Duration::from_secs(30),
            jkb_core::activity::Waited {
                writer: Duration::ZERO,
                reader: Duration::ZERO,
            },
        );
        assert!(!t.line().contains("over_budget_ms"), "{}", t.line());
        assert_eq!(
            Request::NotifyOpenSessions {}.budget(),
            Some(Duration::from_secs(1))
        );
        let summary: Request =
            serde_json::from_value(serde_json::json!({ "op": "session.summary" })).unwrap();
        assert_eq!(summary.read_lane(), Some(jkb_api::ReadLane::Summary));
        assert_eq!(summary.budget(), Some(Duration::from_secs(5)));
    }

    /// Each heavy lane's stall line names its lane.
    #[test]
    fn a_held_heavy_lane_is_named_in_its_stall_line() {
        for (thread, name) in [
            (Thread::Summary, "summary"),
            (Thread::Board, "board"),
            (Thread::History, "history"),
            (Thread::Designs, "designs"),
        ] {
            let mut w = Watchdog::new(thread, Duration::from_secs(5));
            let lines = w.observe(snap(1, Some(6), "task.board", 0), Instant::now());
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert!(
                lines[0].starts_with(&format!(
                    "jkb serve: {name} stalled: task.board has held it"
                )),
                "{lines:?}"
            );
        }
    }
}
