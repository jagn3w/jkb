//! **The connection tracer**: the one owner of each [`crate::Db`] connection's `sqlite3_trace_v2`
//! slot, serving every consumer of it.
//!
//! A connection has one trace callback, and a second `trace_v2` silently replaces the first: two
//! consumers that each installed their own would switch each other off, a rule every caller would
//! have to remember. So the slot belongs to this type, installed by the connection's thread before
//! its first job (`Db::from_connection`, after the migrations `db::open` ran, which are therefore
//! never traced), and each consumer fills a slot of it instead:
//!
//! - **The slow-statement observer** ([`crate::Db::on_slow_statement`]): a statement that runs for
//!   its threshold or longer is reported with its label, prepared text, time, the virtual-machine
//!   and full-scan steps of *that run* (the deltas of `SQLITE_STMTSTATUS_VM_STEP` and
//!   `SQLITE_STMTSTATUS_FULLSCAN_STEP` between its `SQLITE_TRACE_STMT` and its
//!   `SQLITE_TRACE_PROFILE`: the counters accumulate over a cached statement's life), and its query
//!   plan. The plan is read **after the job's caller has its answer** ([`Tracer::after_reply`]), so no
//!   caller waits on it, and cached per text.
//! - **The plan audit** (tests, and the `plan-audit` feature every crate that tests the store turns
//!   on): every distinct statement text the process runs is `EXPLAIN QUERY PLAN`ed once, after its
//!   job and before its reply ([`Tracer::after_job`]), and a full scan of a large table not through a
//!   covering index, or any scan of the session registry, that `plan_audit::suite::SUITE` does not
//!   allow becomes a finding the job's caller panics on (`Db::submit_timed`). Off in every other
//!   build: the field and its work are compiled out.
//!
//! Nothing it records holds a bound value: the text is the statement as prepared, `?N` and all.
//!
//! Only a [`crate::Db`]'s connections carry a tracer. The tests that install their own `trace_v2`
//! (the statement counters of `queue::tests` and `work_state::tests`, `plan_audit::traced` and
//! `plan_audit::steps`) do so on bare connections they open themselves, and a job's closure cannot
//! replace a `Db` connection's: it is handed a shared reference, and `trace_v2` takes `&mut`.

use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rusqlite::trace::{TraceEvent, TraceEventCodes};
use rusqlite::{Connection, StatementStatus};

/// A statement that ran past a [`crate::Db::on_slow_statement`] threshold, as its observer is told
/// of it. Holds no bound value.
#[derive(Debug)]
pub struct SlowStatement<'a> {
    /// The label of the job it ran in ([`crate::activity::labelled`]): an op's name.
    pub label: &'static str,
    /// Its prepared text, `?N` placeholders and all.
    pub sql: &'a str,
    /// How long it ran, in the VFS clock's whole milliseconds.
    pub took: Duration,
    /// The virtual-machine steps of this run.
    pub vm_steps: i64,
    /// The steps of this run that walked a table or index from end to end: above zero, the
    /// statement read something whole that no index narrowed.
    pub fullscan_steps: i64,
    /// Its query plan's detail lines, read after the job's caller was answered; empty when it could
    /// not be read (the statement named a temporary table its job dropped, say).
    pub plan: &'a [String],
}

/// The observer a [`crate::Db::on_slow_statement`] call installs.
pub(crate) type SlowObserver = Box<dyn Fn(&SlowStatement<'_>) + Send>;

/// How many statements' plans the slow path keeps.
const PLAN_CACHE: usize = 256;

/// The slow-statement slot: the threshold and who to tell.
struct Slow {
    threshold: Duration,
    observer: SlowObserver,
}

/// A slow statement waiting for its plan, read once its job's caller has its answer.
struct Pending {
    hash: u64,
    sql: String,
    took: Duration,
    vm_steps: i64,
    fullscan_steps: i64,
}

/// What the trace callback and the connection's thread share. Only the connection's own thread ever
/// touches it — the callback runs inside a statement on that thread — so the lock is never contended;
/// it is a lock only because the callback must be `Send`.
#[derive(Default)]
struct State {
    slow: Option<Slow>,
    /// Each running statement's step counters at its start, by text hash.
    started: HashMap<u64, (i32, i32)>,
    pending: Vec<Pending>,
    /// Plans of slow statements already read, most recent last.
    plans: VecDeque<(u64, Vec<String>)>,
    /// Set while the tracer runs statements of its own, whose events it ignores.
    quiet: bool,
    /// The statement texts this connection ran that the process had not yet audited.
    #[cfg(any(test, feature = "plan-audit"))]
    unaudited: Vec<String>,
    /// The texts this connection has already offered the audit, so a repeat never reaches its
    /// process-wide set.
    #[cfg(any(test, feature = "plan-audit"))]
    offered: std::collections::HashSet<u64>,
    /// How many statements it has seen start (for the test that migrations are not traced).
    #[cfg(test)]
    stmts: usize,
}

/// A connection's tracer (see the module docs). Clones share one.
#[derive(Clone, Default)]
pub(crate) struct Tracer {
    state: Arc<Mutex<State>>,
    /// The plan audit's findings not yet handed to a caller.
    #[cfg(any(test, feature = "plan-audit"))]
    findings: Arc<Mutex<Vec<crate::plan_audit::Finding>>>,
}

/// `m` locked, a poisoned lock taken as it is: what it guards is a cache and a queue, never an
/// invariant a panic could break halfway.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The key a statement's text is known by.
fn hash_of(sql: &str) -> u64 {
    let mut h = DefaultHasher::new();
    sql.hash(&mut h);
    h.finish()
}

/// `sql`'s query plan's detail lines, by `EXPLAIN QUERY PLAN` on `conn` with every parameter bound
/// NULL (a plan `SQLite` makes without values); `None` when it cannot be read.
pub(crate) fn plan_lines(conn: &Connection, sql: &str) -> Option<Vec<String>> {
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).ok()?;
    let nulls = std::iter::repeat_n(rusqlite::types::Null, stmt.parameter_count());
    let lines = stmt
        .query_map(rusqlite::params_from_iter(nulls), |r| r.get::<_, String>(3))
        .ok()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .ok();
    lines
}

impl Tracer {
    /// Whether any consumer wants this connection's events.
    fn mask(&self) -> TraceEventCodes {
        let mut mask = TraceEventCodes::empty();
        if cfg!(any(test, feature = "plan-audit")) {
            mask |= TraceEventCodes::SQLITE_TRACE_STMT;
        }
        if lock(&self.state).slow.is_some() {
            mask |= TraceEventCodes::SQLITE_TRACE_STMT | TraceEventCodes::SQLITE_TRACE_PROFILE;
        }
        mask
    }

    /// Put this tracer in `conn`'s trace slot, for the events its consumers want (none: the slot
    /// emptied).
    ///
    /// # Errors
    /// `SQLite`'s, installing it.
    pub(crate) fn install(&self, conn: &mut Connection) -> rusqlite::Result<()> {
        let mask = self.mask();
        if mask.is_empty() {
            return conn.trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>);
        }
        let tracer = self.clone();
        conn.trace_v2(mask, Some(move |e: TraceEvent<'_>| tracer.on_event(&e)))
    }

    /// Fill the slow-statement slot, replacing any observer before it, and reinstall.
    ///
    /// # Errors
    /// `SQLite`'s, installing it.
    pub(crate) fn set_slow(
        &self,
        conn: &mut Connection,
        threshold: Duration,
        observer: SlowObserver,
    ) -> rusqlite::Result<()> {
        {
            let mut s = lock(&self.state);
            s.slow = Some(Slow {
                threshold,
                observer,
            });
            s.started.clear();
        }
        self.install(conn)
    }

    /// One trace event, on the connection's thread.
    fn on_event(&self, event: &TraceEvent<'_>) {
        match event {
            TraceEvent::Stmt(stmt, text) => {
                // A trigger's subprogram is traced as a comment naming it, mid-statement.
                if text.trim_start().starts_with("--") {
                    return;
                }
                let mut s = lock(&self.state);
                if s.quiet {
                    return;
                }
                #[cfg(test)]
                {
                    s.stmts += 1;
                }
                let hash = hash_of(text);
                if s.slow.is_some() {
                    let at = (
                        stmt.get_status(StatementStatus::VmStep),
                        stmt.get_status(StatementStatus::FullscanStep),
                    );
                    s.started.insert(hash, at);
                }
                #[cfg(any(test, feature = "plan-audit"))]
                if s.offered.insert(hash) && crate::plan_audit::first_sight(hash, text) {
                    s.unaudited.push((*text).to_owned());
                }
            }
            TraceEvent::Profile(stmt, took) => {
                let mut s = lock(&self.state);
                if s.quiet {
                    return;
                }
                let Some(threshold) = s.slow.as_ref().map(|slow| slow.threshold) else {
                    return;
                };
                let sql = stmt.sql();
                let hash = hash_of(&sql);
                let (vm, fs) = s.started.remove(&hash).unwrap_or((0, 0));
                if *took >= threshold {
                    let vm_steps =
                        i64::from(stmt.get_status(StatementStatus::VmStep)) - i64::from(vm);
                    let fullscan_steps =
                        i64::from(stmt.get_status(StatementStatus::FullscanStep)) - i64::from(fs);
                    s.pending.push(Pending {
                        hash,
                        sql: sql.into_owned(),
                        took: *took,
                        vm_steps,
                        fullscan_steps,
                    });
                }
            }
            _ => {}
        }
    }

    /// Run `f` on `conn` with this tracer deaf to the statements it runs.
    fn quietly<T>(&self, f: impl FnOnce() -> T) -> T {
        lock(&self.state).quiet = true;
        let out = f();
        lock(&self.state).quiet = false;
        out
    }

    /// After a job's closure returned and before its caller is answered: audit the statement texts
    /// it ran that the process had not seen, recording a finding for its caller to raise.
    #[cfg(any(test, feature = "plan-audit"))]
    pub(crate) fn after_job(&self, conn: &Connection, label: &'static str) {
        let texts = std::mem::take(&mut lock(&self.state).unaudited);
        if texts.is_empty() {
            return;
        }
        let found = self.quietly(|| crate::plan_audit::audit(conn, label, texts));
        if !found.is_empty() {
            lock(&self.findings).extend(found);
        }
    }

    /// Nothing to audit in a build without the plan audit.
    #[cfg(not(any(test, feature = "plan-audit")))]
    #[allow(clippy::unused_self)] // the same call the audited build makes
    pub(crate) fn after_job(&self, _conn: &Connection, _label: &'static str) {}

    /// The plan audit's findings since the last call, taken.
    #[cfg(any(test, feature = "plan-audit"))]
    pub(crate) fn take_findings(&self) -> Vec<crate::plan_audit::Finding> {
        std::mem::take(&mut *lock(&self.findings))
    }

    /// How many statements this tracer has seen start.
    #[cfg(test)]
    pub(crate) fn statements_seen(&self) -> usize {
        lock(&self.state).stmts
    }

    /// After a job's caller was answered: read each slow statement's plan and tell the observer.
    pub(crate) fn after_reply(&self, conn: &Connection, label: &'static str) {
        let pending = std::mem::take(&mut lock(&self.state).pending);
        for p in pending {
            let cached = {
                let mut s = lock(&self.state);
                let at = s.plans.iter().position(|(h, _)| *h == p.hash);
                at.and_then(|i| s.plans.remove(i)).map(|(_, plan)| plan)
            };
            let plan = cached.unwrap_or_else(|| {
                self.quietly(|| plan_lines(conn, &p.sql))
                    .unwrap_or_default()
            });
            let s = &mut *lock(&self.state);
            if let Some(slow) = &s.slow {
                (slow.observer)(&SlowStatement {
                    label,
                    sql: &p.sql,
                    took: p.took,
                    vm_steps: p.vm_steps,
                    fullscan_steps: p.fullscan_steps,
                    plan: &plan,
                });
            }
            if !plan.is_empty() {
                if s.plans.len() >= PLAN_CACHE {
                    s.plans.pop_front();
                }
                s.plans.push_back((p.hash, plan));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Tracer;
    use std::time::{Duration, Instant};

    /// The slow path's cost per statement: 100k `SELECT 1` with no tracer, then with the slow slot
    /// filled (threshold an hour, so nothing is reported). Run by hand:
    /// `./scripts/test.sh -p jkb-core --lib tracer_cost_per_statement -- --ignored --nocapture`.
    /// The plan audit's own events are a test build's, so this measures without them: a bare
    /// connection, not a `Db`'s.
    #[test]
    #[ignore = "a measurement, not a check: run by hand"]
    fn tracer_cost_per_statement() {
        const N: u32 = 100_000;
        let registry = crate::in_tree_registry().unwrap();
        let run = |conn: &rusqlite::Connection| {
            let started = Instant::now();
            for _ in 0..N {
                let one: i64 = conn
                    .prepare_cached("SELECT 1")
                    .unwrap()
                    .query_row([], |r| r.get(0))
                    .unwrap();
                assert_eq!(one, 1);
            }
            started.elapsed()
        };
        let mut conn = crate::db::open_in_memory_registered(&registry).unwrap();
        let bare = run(&conn);
        // Slow slot only: the audit's STMT events are not what production pays.
        let tracer = Tracer::default();
        tracer
            .set_slow(&mut conn, Duration::from_hours(1), Box::new(|_| {}))
            .unwrap();
        let with_slot = run(&conn);
        let per = |d: Duration| d.as_secs_f64() * 1e9 / f64::from(N);
        println!(
            "tracer_cost_per_statement: bare {:.0} ns, traced {:.0} ns, cost {:.0} ns per statement",
            per(bare),
            per(with_slot),
            per(with_slot) - per(bare)
        );
    }
}
