//! What a [`crate::Db`]'s connection thread is doing, for a process that must say where its time
//! went: `jkb serve` logs, per op, how long it waited for the writer (and the reader), and a watchdog
//! of its own logs a job that has held the writer for seconds, and how many wait behind it.
//!
//! **Cheap by construction.** Each job a [`crate::Db`] runs costs two clock reads, a handful of
//! relaxed atomics and one uncontended lock (the label). Nothing here is ever written to disk or
//! formatted on the hot path; the reader of it — the watchdog — polls [`Activity::snapshot`].
//!
//! **Labels are op names, never data.** A label is a `&'static str`, so it can only be a name compiled
//! into the binary (an op's, say), never a request's contents.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The label a job is given when no [`labelled`] scope names one: work a process does on its own (a
/// background poller's read, a migration), not a request's.
pub const UNLABELLED: &str = "unlabelled";

thread_local! {
    /// The label this thread's jobs are given ([`labelled`]).
    static LABEL: Cell<&'static str> = const { Cell::new(UNLABELLED) };
    /// How long this thread's jobs waited in a writer's queue, since [`labelled`] began.
    static WRITER_WAIT: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    /// How long this thread's jobs waited in a reader's queue, since [`labelled`] began.
    static READER_WAIT: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    /// When this thread's reads must have finished, and the budget that deadline came from
    /// ([`read_deadline`]).
    static DEADLINE: Cell<Option<(Instant, Duration)>> = const { Cell::new(None) };
}

/// Run `f` with every read this thread submits to a [`crate::Db::reader`] bounded by `budget`,
/// counted from now: a statement still running once it has passed is stopped, and the read answers
/// [`crate::Error::ReadTimeout`] whatever its closure returned. The deadline covers the whole scope,
/// so an op made of several reads is bounded as a whole, and time a read spends queued counts
/// against it. Scopes nest, and an inner one never extends an outer one: the earlier deadline holds.
/// The enclosing deadline is restored after, by a guard, so a panic out of `f` restores it too.
///
/// Only a reader's connection is stopped: a write is never cut short part way, and an in-memory
/// database, whose [`crate::Db::reader`] is its writer, ignores the deadline.
pub fn read_deadline<R>(budget: Duration, f: impl FnOnce() -> R) -> R {
    let now = Instant::now();
    let mine = now.checked_add(budget).map(|at| (at, budget));
    let outer = DEADLINE.with(Cell::get);
    let next = match (outer, mine) {
        (Some(o), Some(m)) if o.0 <= m.0 => Some(o),
        (_, Some(m)) => Some(m),
        // A budget too long to represent is no bound at all.
        (o, None) => o,
    };
    let _restore = DeadlineScope(outer);
    DEADLINE.with(|d| d.set(next));
    f()
}

/// Puts the enclosing [`read_deadline`] back when the scope ends, by return or by panic.
struct DeadlineScope(Option<(Instant, Duration)>);

impl Drop for DeadlineScope {
    fn drop(&mut self) {
        DEADLINE.with(|d| d.set(self.0));
    }
}

/// The deadline this thread's next job is given, and the budget it came from.
pub(crate) fn current_deadline() -> Option<(Instant, Duration)> {
    DEADLINE.with(Cell::get)
}

/// The deadline of the job a reader's connection thread is running, shared with the connection's
/// progress handler, which stops a statement once it has passed. The handler runs on the
/// connection's own thread and reads that thread's current job's deadline, so it can never stop the
/// next job.
#[derive(Debug)]
pub(crate) struct Deadline {
    epoch: Instant,
    /// The running job's deadline in microseconds since `epoch`, plus one; 0 for none.
    at: AtomicU64,
    /// Whether the running job's deadline has passed while it ran (or before it began).
    fired: AtomicBool,
}

impl Deadline {
    pub(crate) fn new() -> Self {
        Self {
            epoch: Instant::now(),
            at: AtomicU64::new(0),
            fired: AtomicBool::new(false),
        }
    }

    fn micros(&self, at: Instant) -> u64 {
        u64::try_from(at.saturating_duration_since(self.epoch).as_micros()).unwrap_or(u64::MAX - 1)
    }

    /// A job is about to run under `deadline`: arm it, and mark it fired at once if it has passed.
    pub(crate) fn arm(&self, deadline: Option<Instant>) {
        self.fired.store(false, Ordering::Relaxed);
        match deadline {
            None => self.at.store(0, Ordering::Relaxed),
            Some(at) => {
                self.at.store(self.micros(at) + 1, Ordering::Relaxed);
                if Instant::now() >= at {
                    self.fired.store(true, Ordering::Relaxed);
                }
            }
        }
    }

    /// The job ended: disarm, and say whether its deadline fired.
    pub(crate) fn disarm(&self) -> bool {
        self.at.store(0, Ordering::Relaxed);
        self.fired.swap(false, Ordering::Relaxed)
    }

    /// The progress handler's question: has the running job's deadline passed? Marks it fired when
    /// it has, so the read fails even if its closure swallowed the stopped statement.
    pub(crate) fn passed(&self) -> bool {
        let at = self.at.load(Ordering::Relaxed);
        if at == 0 {
            return false;
        }
        if self.micros(Instant::now()) + 1 >= at {
            self.fired.store(true, Ordering::Relaxed);
            return true;
        }
        false
    }
}

/// How long one [`labelled`] scope's jobs waited for a connection thread to take them — the queue
/// only, not the time the job itself then ran.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Waited {
    /// In the writer's queue.
    pub writer: Duration,
    /// In a reader's queue ([`crate::Db::reader`]).
    pub reader: Duration,
}

/// Run `f` with every job this thread submits to a [`crate::Db`] labelled `label`, and return what it
/// returned with how long those jobs waited in their connection's queue. The previous label and
/// totals are restored after — by a guard, so a panic out of `f` restores them too — and scopes nest.
pub fn labelled<R>(label: &'static str, f: impl FnOnce() -> R) -> (R, Waited) {
    let mut scope = Scope(Some(Outer {
        label: LABEL.with(|l| l.replace(label)),
        writer: WRITER_WAIT.with(|w| w.replace(Duration::ZERO)),
        reader: READER_WAIT.with(|w| w.replace(Duration::ZERO)),
    }));
    let out = f();
    let waited = scope.0.take().map(Outer::restore).unwrap_or_default();
    (out, waited)
}

/// What a [`labelled`] scope replaced: the enclosing label and the enclosing totals so far.
struct Outer {
    label: &'static str,
    writer: Duration,
    reader: Duration,
}

impl Outer {
    /// Put the enclosing label and totals back, the scope's own waits added to them (an enclosing
    /// scope counts what this one waited too), and say what the scope waited.
    fn restore(self) -> Waited {
        let waited = Waited {
            writer: WRITER_WAIT.with(|w| w.replace(self.writer)),
            reader: READER_WAIT.with(|w| w.replace(self.reader)),
        };
        LABEL.with(|l| l.set(self.label));
        WRITER_WAIT.with(|w| w.set(w.get() + waited.writer));
        READER_WAIT.with(|w| w.set(w.get() + waited.reader));
        waited
    }
}

/// Restores a [`labelled`] scope's [`Outer`] when dropped without having restored it: when `f`
/// panicked, so a thread that catches the panic (a blocking pool's, reused) does not label its next
/// jobs with a scope that has ended.
struct Scope(Option<Outer>);

impl Drop for Scope {
    fn drop(&mut self) {
        if let Some(outer) = self.0.take() {
            outer.restore();
        }
    }
}

/// The label this thread's next job is given.
pub(crate) fn current_label() -> &'static str {
    LABEL.with(Cell::get)
}

/// Add a job's queue wait to this thread's running total.
pub(crate) fn add_wait(reader: bool, waited: Duration) {
    let cell = if reader { &READER_WAIT } else { &WRITER_WAIT };
    cell.with(|w| w.set(w.get() + waited));
}

/// A connection thread's activity, shared by every clone of its [`crate::Db`].
#[derive(Debug)]
pub struct Activity {
    /// Whether the thread is a [`crate::Db::reader`]'s, whose queue waits count as a reader's.
    reader: bool,
    epoch: Instant,
    /// Jobs submitted and not yet begun.
    queued: AtomicUsize,
    /// Jobs begun, ever: which job is running, so a watchdog reports each stall once.
    begun: AtomicU64,
    /// When the running job began, in microseconds since `epoch` plus one; 0 when idle.
    busy_since: AtomicU64,
    /// The running job's label (the last one's, when idle).
    label: Mutex<&'static str>,
}

impl Activity {
    /// A thread's activity before its first job: a reader's when `reader`.
    #[must_use]
    pub fn new(reader: bool) -> Self {
        Self {
            reader,
            epoch: Instant::now(),
            queued: AtomicUsize::new(0),
            begun: AtomicU64::new(0),
            busy_since: AtomicU64::new(0),
            label: Mutex::new(UNLABELLED),
        }
    }

    /// Whether this is a [`crate::Db::reader`]'s thread.
    #[must_use]
    pub const fn is_reader(&self) -> bool {
        self.reader
    }
}

/// What a connection thread was doing at one moment ([`Activity::snapshot`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Snapshot {
    /// Which job is running (they are numbered from 1 as they begin), or the last to begin when idle.
    pub job: u64,
    /// How long the running job has run; `None` when the thread is idle.
    pub busy_for: Option<Duration>,
    /// The running job's label (the last job's when idle).
    pub label: &'static str,
    /// How many jobs wait behind it.
    pub queued: usize,
}

impl Activity {
    fn micros_since_epoch(&self, at: Instant) -> u64 {
        u64::try_from(at.saturating_duration_since(self.epoch).as_micros()).unwrap_or(u64::MAX - 1)
    }

    /// A job was handed to the thread.
    pub(crate) fn submitted(&self) {
        self.queued.fetch_add(1, Ordering::Relaxed);
    }

    /// A job submitted was never handed over (the thread had ended).
    pub(crate) fn withdrawn(&self) {
        self.queued.fetch_sub(1, Ordering::Relaxed);
    }

    /// The thread took a job labelled `label`.
    pub(crate) fn begin(&self, label: &'static str) {
        if let Ok(mut l) = self.label.lock() {
            *l = label;
        }
        self.busy_since.store(
            self.micros_since_epoch(Instant::now()) + 1,
            Ordering::Release,
        );
        self.begun.fetch_add(1, Ordering::AcqRel);
        self.queued.fetch_sub(1, Ordering::Relaxed);
    }

    /// The running job's label (the last one's, when idle).
    pub(crate) fn label(&self) -> &'static str {
        self.label.lock().map_or(UNLABELLED, |l| *l)
    }

    /// The thread finished its job.
    pub(crate) fn end(&self) {
        self.busy_since.store(0, Ordering::Release);
    }

    /// What the thread is doing now.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        let job = self.begun.load(Ordering::Acquire);
        let since = self.busy_since.load(Ordering::Acquire);
        let label = self.label.lock().map_or(UNLABELLED, |l| *l);
        let now = self.micros_since_epoch(Instant::now());
        Snapshot {
            job,
            busy_for: (since != 0).then(|| Duration::from_micros(now.saturating_sub(since - 1))),
            label,
            queued: self.queued.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scope_labels_and_totals_its_own_waits_and_restores_the_outer_ones() {
        let ((), outer) = labelled("outer", || {
            assert_eq!(current_label(), "outer");
            add_wait(false, Duration::from_millis(3));
            let ((), inner) = labelled("inner", || {
                assert_eq!(current_label(), "inner");
                add_wait(false, Duration::from_millis(5));
                add_wait(true, Duration::from_millis(7));
            });
            assert_eq!(
                inner,
                Waited {
                    writer: Duration::from_millis(5),
                    reader: Duration::from_millis(7)
                }
            );
            assert_eq!(current_label(), "outer");
        });
        assert_eq!(outer.writer, Duration::from_millis(8));
        assert_eq!(outer.reader, Duration::from_millis(7));
        assert_eq!(current_label(), UNLABELLED);
    }

    /// A panic out of a scope restores the label and totals it replaced, its own waits counted in
    /// the enclosing scope's.
    #[test]
    fn a_panicking_scope_restores_the_outer_label_and_totals() {
        let ((), outer) = labelled("outer", || {
            add_wait(false, Duration::from_millis(2));
            let panicked = std::panic::catch_unwind(|| {
                labelled("inner", || {
                    add_wait(true, Duration::from_millis(4));
                    panic!("the scope's work failed");
                })
            });
            assert!(panicked.is_err());
            assert_eq!(current_label(), "outer");
            add_wait(false, Duration::from_millis(1));
        });
        assert_eq!(
            outer,
            Waited {
                writer: Duration::from_millis(3),
                reader: Duration::from_millis(4)
            }
        );
        assert_eq!(current_label(), UNLABELLED);
        let ((), fresh) = labelled("fresh", || ());
        assert_eq!(fresh, Waited::default());
    }

    /// An inner scope never extends an outer one, a shorter inner one holds inside it, and each
    /// scope's end restores the deadline it replaced — after a panic too.
    #[test]
    fn read_deadline_scopes_nest_and_restore() {
        assert_eq!(current_deadline(), None);
        let long = Duration::from_hours(1);
        read_deadline(Duration::from_secs(10), || {
            let outer = current_deadline().unwrap();
            assert_eq!(outer.1, Duration::from_secs(10));
            read_deadline(long, || assert_eq!(current_deadline(), Some(outer)));
            read_deadline(Duration::ZERO, || {
                assert_eq!(current_deadline().unwrap().1, Duration::ZERO);
            });
            assert_eq!(current_deadline(), Some(outer));
            let panicked = std::panic::catch_unwind(|| {
                read_deadline(Duration::ZERO, || panic!("the scope's work failed"));
            });
            assert!(panicked.is_err());
            assert_eq!(current_deadline(), Some(outer));
        });
        assert_eq!(current_deadline(), None);
    }

    /// A job's deadline is its own: armed past, it has fired; disarmed, the next job's question
    /// starts clean.
    #[test]
    fn a_deadline_fires_for_its_own_job_only() {
        let d = Deadline::new();
        assert!(!d.passed());
        d.arm(Some(Instant::now()));
        assert!(d.passed());
        assert!(d.disarm());
        assert!(!d.passed());
        d.arm(Instant::now().checked_add(Duration::from_hours(1)));
        assert!(!d.passed());
        assert!(!d.disarm());
        d.arm(None);
        assert!(!d.passed());
        assert!(!d.disarm());
    }

    #[test]
    fn a_snapshot_says_who_holds_the_thread_and_how_many_wait() {
        let a = Activity::new(false);
        let idle = a.snapshot();
        assert_eq!((idle.job, idle.busy_for, idle.queued), (0, None, 0));
        a.submitted();
        a.submitted();
        a.begin("task.show");
        let busy = a.snapshot();
        assert_eq!((busy.job, busy.label, busy.queued), (1, "task.show", 1));
        assert!(busy.busy_for.is_some());
        a.end();
        assert_eq!(a.snapshot().busy_for, None);
    }
}
