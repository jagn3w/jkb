//! The single-writer actor and the [`Db`] handle.
//!
//! `SQLite` allows many readers but only one writer. Each [`Db`] handle owns one `Connection` on
//! one background thread, and every read and write through the handle (and its clones) is a job
//! on that thread (design D8), so the handle's writes are serialized with no `unsafe` or lock
//! management. [`Db::reader`] opens a second, `query_only` connection on its own thread, so a long
//! read need not wait behind the writer; under WAL (`db::configure`) a reader never blocks on a
//! writer.
//!
//! **That serialization stops at the handle.** The `jkb sync --watch` service, `jkb serve` and
//! interactive commands are separate processes, each with its own writer connection, and they do
//! contend: callers can and do see `SQLITE_BUSY`. What jkb controls is where and how long:
//!
//! - Every write transaction is `BEGIN IMMEDIATE` (`write_txn_with`), so contention surfaces at
//!   `BEGIN`, where `SQLite` invokes the busy handler. A deferred transaction that read first would
//!   meet it at its first write as `SQLITE_BUSY_SNAPSHOT`, which bypasses the busy handler and
//!   fails at once, whatever the timeout.
//! - The busy handler is the connection's `PRAGMA busy_timeout = 5000` (`db::configure`, on the
//!   writer and on every reader). It is **load-bearing**: it is the only wait there is. Nothing in
//!   this module retries, so a write that finds another process holding the write lock for longer
//!   than 5 s fails with `SQLITE_BUSY` (as [`Error::Sqlite`]), which `jkb-api` reports as its
//!   `Busy` error code rather than an internal one. Shortening the timeout, or holding the write
//!   lock across slow work inside a `write_txn`, turns ordinary cross-process contention into
//!   failed writes.

use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::Connection;

use crate::activity::{self, Activity, Deadline};
use crate::extension::{Conn, Extension, Registry};
use crate::tracer::{SlowStatement, Tracer};
use crate::{db, Error, Result};

/// If `path` looks like it lives inside a known cloud-sync folder (see the marker
/// list in the body), return a warning. Running a live database from such a folder
/// can corrupt it (design D23).
#[must_use]
pub fn cloud_sync_warning(path: &Path) -> Option<String> {
    const MARKERS: &[&str] = &[
        "Dropbox",
        "CloudStorage",
        "iCloud",
        "Google Drive",
        "OneDrive",
    ];
    let text = path.to_string_lossy();
    for marker in MARKERS {
        if text.contains(*marker) {
            return Some(format!(
                "database path appears to be inside a cloud-sync folder ({marker}); \
                 running a live database there can corrupt it"
            ));
        }
    }
    None
}

/// A unit of work to run on the writer thread: its label ([`activity::labelled`]), when it was
/// submitted, and the work, handed how long it waited. The result is delivered back to the caller
/// through a channel the closure captures.
struct Job {
    label: &'static str,
    submitted: Instant,
    /// When a reader must stop this job ([`activity::read_deadline`]), and the budget it came from.
    deadline: Option<(Instant, Duration)>,
    run: Work,
}

/// A [`Job`]'s work: run on the connection, told how long the job waited in the queue, and handed
/// the connection's [`Deadline`] (a reader's only) to ask, once the work is done, whether it fired.
/// It returns its [`Reply`] rather than answering itself, so the thread can mark itself idle first.
type Work = Box<dyn FnOnce(&mut Connection, Duration, Option<&Deadline>) -> Reply + Send>;

/// Hands a finished [`Job`]'s answer to its caller. Called only once the thread's [`Activity`] says
/// the job ended: a caller holding its answer, or a watchdog asked after it, never sees the job as
/// still running.
type Reply = Box<dyn FnOnce() + Send>;

/// Metadata for a write transaction: the `txn_id` groups all changelog entries of
/// one logical change (so it can be undone as a unit) and records who made it.
pub struct WriteMeta {
    /// Monotonic id grouping this transaction's changelog entries.
    pub txn_id: i64,
    /// Who initiated the change (e.g. `"cli"`, `"mcp"`).
    pub actor: String,
    /// The registry the database was opened with ([`WriteMeta::registry`]).
    registry: Arc<Registry>,
}

impl WriteMeta {
    /// The registry the database this transaction writes was opened with, so a function holding
    /// only `meta` cannot be handed a different one.
    #[must_use]
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// Metadata for a transaction a test drives by hand on a bare connection, with every in-tree
    /// extension registered.
    #[cfg(test)]
    pub(crate) fn for_test(txn_id: i64, actor: impl Into<String>) -> Self {
        Self {
            txn_id,
            actor: actor.into(),
            registry: crate::in_tree_registry().expect("the in-tree registry is valid"),
        }
    }

    /// Metadata for a transaction a test drives by hand on a bare connection, under `registry` —
    /// so a test can reach code behind the open guard with a registry the database's rows were
    /// not written under.
    #[cfg(test)]
    pub(crate) fn for_test_with(txn_id: i64, actor: impl Into<String>, registry: Registry) -> Self {
        Self {
            txn_id,
            actor: actor.into(),
            registry: Arc::new(registry),
        }
    }
}

/// Registers a statically-linked `SQLite` extension so connections opened
/// *afterwards* gain it (the shape of `sqlite3_auto_extension`).
///
/// `jkb-core` owns *when* extensions are registered — before it opens a connection —
/// because it owns the connection lifecycle (design D15: core owns
/// connection/extension/PRAGMA setup). The extension crate owns the actual (often
/// `unsafe`) FFI: e.g. pass `jkb_index::register` for `sqlite-vec`. This mirrors the
/// `Embedder` seam (trait in `jkb-types`, impls in `jkb-embed`): core defines the
/// *when*, the plugin crate provides the *what*.
pub type ExtensionRegistrar = fn();

/// A cheap-to-clone handle to the database.
///
/// Cloning clones a channel sender; every clone talks to the same writer thread.
/// The worker exits when the last `Db` clone is dropped.
#[derive(Clone)]
pub struct Db {
    tx: mpsc::Sender<Job>,
    /// The database file path, or `None` for an in-memory database.
    path: Option<PathBuf>,
    /// What its connection thread is doing ([`Db::activity`]), and whether it is a [`Db::reader`]'s.
    activity: Arc<Activity>,
    /// The extensions this database was opened with ([`Db::registry`]).
    registry: Arc<Registry>,
    /// Its connection's trace slot ([`crate::tracer`]).
    pub(crate) tracer: Tracer,
}

impl Db {
    /// Open (or create) a database at `path` with every in-tree extension
    /// ([`crate::EXTENSIONS`]) and start its writer thread.
    ///
    /// # Errors
    /// Returns an error if the database cannot be opened, configured, or migrated —
    /// [`Error::MigrationNumbering`] when this build's own migrations are misnumbered.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        Self::open_registered(path, crate::in_tree_registry()?)
    }

    /// Open (or create) a database at `path` with `extensions` (plus what they require, and the
    /// kernel), first running each `SQLite` registrar so the connection this opens (and any opened
    /// later in the process) gains those `SQLite` extensions. Use this to enable `sqlite-vec`:
    /// `Db::open_with(path, &[jkb_index::register], jkb_core::EXTENSIONS)`.
    ///
    /// An empty `extensions` opens the kernel alone, which refuses a database holding rows of any
    /// extension's table ([`crate::extension`]).
    ///
    /// # Errors
    /// Returns an error if the extension set is malformed ([`Error::Extension`]), or the database
    /// cannot be opened, configured, or migrated, or holds data of an extension not listed.
    pub fn open_with<P: AsRef<Path>>(
        path: P,
        registrars: &[ExtensionRegistrar],
        extensions: &[&'static Extension],
    ) -> Result<Self> {
        for &register in registrars {
            register();
        }
        Self::open_registered(path, Arc::new(Registry::new(extensions)?))
    }

    pub(crate) fn open_registered<P: AsRef<Path>>(
        path: P,
        registry: Arc<Registry>,
    ) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let conn = db::open(&path, &registry)?;
        Ok(Self::from_connection(conn, Some(path), None, registry))
    }

    /// Open a fresh in-memory database with every in-tree extension and its own writer thread (for
    /// tests).
    ///
    /// # Errors
    /// Returns an error if configuration or migration fails.
    pub fn open_in_memory() -> Result<Self> {
        Self::open_in_memory_registered(crate::in_tree_registry()?)
    }

    /// Open a fresh in-memory database with `extensions`, first running each `SQLite` registrar
    /// (see [`Db::open_with`]).
    ///
    /// # Errors
    /// Returns an error if the extension set is malformed, or configuration or migration fails.
    pub fn open_in_memory_with(
        registrars: &[ExtensionRegistrar],
        extensions: &[&'static Extension],
    ) -> Result<Self> {
        for &register in registrars {
            register();
        }
        Self::open_in_memory_registered(Arc::new(Registry::new(extensions)?))
    }

    fn open_in_memory_registered(registry: Arc<Registry>) -> Result<Self> {
        let conn = db::open_in_memory_registered(&registry)?;
        Ok(Self::from_connection(conn, None, None, registry))
    }

    /// A handle running every job on `conn`'s own thread: a [`Db::reader`]'s when it has a
    /// `deadline`, the one its connection's progress handler reads.
    fn from_connection(
        mut conn: Connection,
        path: Option<PathBuf>,
        deadline: Option<Arc<Deadline>>,
        registry: Arc<Registry>,
    ) -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        let activity = Arc::new(Activity::new(deadline.is_some()));
        let watched = Arc::clone(&activity);
        let tracer = Tracer::default();
        let on_thread = tracer.clone();
        thread::spawn(move || {
            // Before the first job, after the migrations `db::open` ran: they are never traced. A
            // slot that will not take the tracer leaves the connection untraced, not unserved.
            let _ = on_thread.install(&mut conn);
            // Runs until every sender (every `Db` clone) is dropped.
            while let Ok(job) = rx.recv() {
                watched.begin(job.label);
                // Armed for this job alone, and disarmed by the work itself before it answers, so
                // the handler never stops the next job with this one's deadline.
                if let Some(d) = &deadline {
                    d.arm(job.deadline.map(|(at, _)| at));
                }
                let reply = (job.run)(&mut conn, job.submitted.elapsed(), deadline.as_deref());
                // Before the answer, so the caller can raise what the audit found.
                on_thread.after_job(&conn, job.label);
                // Idle before the caller hears, never after: answered first, a caller that read
                // the activity at once could find its own finished job still running.
                watched.end();
                reply();
                // After it: no caller waits on a slow statement's plan.
                on_thread.after_reply(&conn, job.label);
            }
        });
        Self {
            tx,
            path,
            activity,
            registry,
            tracer,
        }
    }

    /// The extensions this database was opened with — for work outside a transaction, such as
    /// parsing a query; inside one, read [`Conn::registry`] or [`WriteMeta::registry`].
    #[must_use]
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// What this handle's connection thread is doing: the job it is running, for how long, under
    /// which label, and how many wait behind it ([`activity`]). A [`Db::reader`] handle has its own.
    #[must_use]
    pub fn activity(&self) -> &Activity {
        &self.activity
    }

    /// A second handle on this database for reads only, with its own connection and thread, so a
    /// long read through it does not wait behind — or hold up — this handle's writes. Its connection
    /// is `query_only` (a `write_txn` through it fails) and runs no migrations. An in-memory database
    /// has no second connection to open, so there it is this handle.
    ///
    /// # Errors
    /// A failed open (see `db::open_reader`).
    pub fn reader(&self) -> Result<Self> {
        match &self.path {
            None => Ok(self.clone()),
            Some(path) => {
                let deadline = Arc::new(Deadline::new());
                Ok(Self::from_connection(
                    db::open_reader(path, Arc::clone(&deadline))?,
                    Some(path.clone()),
                    Some(deadline),
                    Arc::clone(&self.registry),
                ))
            }
        }
    }

    /// Tell `observer` of every statement on this handle's connection that runs for `threshold` or
    /// longer ([`SlowStatement`]): the label of the job it ran in ([`activity::labelled`], an op's
    /// name), the statement's prepared text, how long it ran, the virtual-machine and full-scan steps
    /// of that run, and its query plan. The text is the statement as prepared, with its `?N`
    /// placeholders, never the values bound to them, so no stored content reaches the observer.
    ///
    /// Through `SQLite`'s per-statement trace callback (`sqlite3_trace_v2`), which only measures: it
    /// changes no statement and no answer. Its clock is the VFS's whole milliseconds (the bundled
    /// `invokeProfileCallback` times by `sqlite3OsCurrentTimeInt64`), so a statement under a
    /// millisecond reports as zero, and a zero threshold reports every one. The observer is called on
    /// the connection's thread once the job's caller has its answer, after the plan is read (once per
    /// text while cached), so no caller waits on either. The callback is the connection's
    /// [`crate::tracer`]'s, which this fills a slot of: a second call (or one on a [`Db::reader`] that
    /// is this handle, in memory) replaces the first observer, and the test build's plan audit stays
    /// on. A caller supplies the observer; core owns the connection it is installed on (design D15).
    ///
    /// # Errors
    /// [`Error::WriterClosed`] if the connection thread has stopped; a `SQLite` error installing it.
    pub fn on_slow_statement<F>(&self, threshold: Duration, observer: F) -> Result<()>
    where
        F: Fn(&SlowStatement<'_>) + Send + 'static,
    {
        let tracer = self.tracer.clone();
        self.submit(move |conn| tracer.set_slow(conn, threshold, Box::new(observer)))?
            .map_err(Error::from)
    }

    /// Hand `f` to the writer thread and block until it returns.
    fn submit<R, F>(&self, f: F) -> Result<R>
    where
        F: FnOnce(&mut Connection) -> R + Send + 'static,
        R: Send + 'static,
    {
        self.submit_timed(f).map(|(out, _)| out)
    }

    /// [`Db::submit`], also saying whether the job ran past this thread's
    /// [`activity::read_deadline`] — on a reader only; a writer's job never does.
    fn submit_timed<R, F>(&self, f: F) -> Result<(R, bool)>
    where
        F: FnOnce(&mut Connection) -> R + Send + 'static,
        R: Send + 'static,
    {
        let (result_tx, result_rx) = mpsc::channel();
        let job = Job {
            label: activity::current_label(),
            submitted: Instant::now(),
            deadline: activity::current_deadline(),
            run: Box::new(move |conn, waited, deadline| {
                let out = f(conn);
                let fired = deadline.is_some_and(Deadline::disarm);
                Box::new(move || {
                    // The receiver may be gone if the caller was cancelled; ignore that.
                    let _ = result_tx.send((out, waited, fired));
                })
            }),
        };
        self.activity.submitted();
        if self.tx.send(job).is_err() {
            self.activity.withdrawn();
            return Err(Error::WriterClosed);
        }
        let (out, waited, fired) = result_rx.recv().map_err(|_| Error::WriterClosed)?;
        activity::add_wait(self.activity.is_reader(), waited);
        // In the caller's thread, never the connection's: a panic there would stop the connection
        // and surface as an unrelated `WriterClosed`. The connection serves the next job either way.
        #[cfg(any(test, feature = "plan-audit"))]
        {
            let found = self.tracer.take_findings();
            assert!(found.is_empty(), "{}", crate::plan_audit::failure(&found));
        }
        Ok((out, fired))
    }

    /// Run a read against the database.
    ///
    /// # Errors
    /// Propagates any error from `f`, or [`Error::WriterClosed`] if the writer
    /// thread has stopped.
    pub fn read<T, F>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Conn<'_>) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        self.read_with(f)
    }

    /// Like [`Db::read`] but generic over the closure's error type `E` (any error
    /// that can absorb a [`Error`]). Lets a caller crate that straddles the
    /// `jkb-core`/`jkb-index` boundary — e.g. `jkb-ingest` — use its own error type
    /// inside the closure and `?` across both.
    ///
    /// Under an [`activity::read_deadline`], a read on a [`Db::reader`] that ran past it answers
    /// [`Error::ReadTimeout`] **whatever `f` returned**: a closure that swallowed its stopped
    /// statement (an `.ok()`, an `unwrap_or`) and returned `Ok` would otherwise hand back a partial
    /// answer as if it were whole. The rule is here, so no caller has to remember it.
    ///
    /// # Errors
    /// Propagates any error from `f`, [`Error::ReadTimeout`] past a deadline, or
    /// [`Error::WriterClosed`] (as `E`).
    pub fn read_with<T, E, F>(&self, f: F) -> std::result::Result<T, E>
    where
        F: FnOnce(&Conn<'_>) -> std::result::Result<T, E> + Send + 'static,
        E: From<Error> + Send + 'static,
        T: Send + 'static,
    {
        let registry = Arc::clone(&self.registry);
        let (label, deadline) = (activity::current_label(), activity::current_deadline());
        let (out, fired) = self.submit_timed(move |conn| f(&Conn::new(conn, &registry)))?;
        if fired {
            return Err(Error::ReadTimeout {
                op: label,
                budget: deadline.map_or(Duration::ZERO, |(_, budget)| budget),
            }
            .into());
        }
        out
    }

    /// Run `f` inside one write transaction. A fresh `txn_id` is allocated and
    /// passed via [`WriteMeta`]; the transaction commits iff `f` returns `Ok`.
    ///
    /// # Errors
    /// [`Error::SchemaNewer`] once a newer jkb has migrated the database; otherwise propagates any
    /// error from `f` or the transaction machinery.
    pub fn write_txn<T, F>(&self, actor: impl Into<String>, f: F) -> Result<T>
    where
        F: FnOnce(&Conn<'_>, &WriteMeta) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        self.write_txn_with(actor, f)
    }

    /// Like [`Db::write_txn`] but generic over the closure's error type `E` (see
    /// [`Db::read_with`]). The transaction machinery's own errors surface as `E` via
    /// `E: From<Error>`.
    ///
    /// # Errors
    /// Propagates any error from `f` or the transaction machinery.
    pub fn write_txn_with<T, E, F>(
        &self,
        actor: impl Into<String>,
        f: F,
    ) -> std::result::Result<T, E>
    where
        F: FnOnce(&Conn<'_>, &WriteMeta) -> std::result::Result<T, E> + Send + 'static,
        E: From<Error> + Send + 'static,
        T: Send + 'static,
    {
        let actor = actor.into();
        let registry = Arc::clone(&self.registry);
        self.submit(move |conn| -> std::result::Result<T, E> {
            // IMMEDIATE, not the default deferred. A deferred transaction whose first
            // statement is a read takes a WAL read snapshot and only upgrades on its first
            // write — and if another process committed in between, SQLite returns
            // `SQLITE_BUSY_SNAPSHOT`, for which it does **not** invoke the busy handler, so
            // `busy_timeout` never applies. Every machine `scripts/setup.sh` sets up runs a
            // `jkb sync --watch` service alongside interactive commands, so that race is
            // ordinary here — and since the sync engine now journals a failed reconcile as
            // `needs_attention`, losing it recorded transient contention as a durable per-file
            // defect. Taking the write lock up front makes contention wait instead.
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(Error::from)?;
            // Under the write lock, so no migration commits between this and `f`'s writes: a
            // process started before a newer jkb migrated the database stops writing here rather
            // than putting this build's row shapes into a schema it does not know.
            crate::migrate::refuse_newer_in(&tx, &registry)?;
            let txn_id: i64 = tx
                .query_row(
                    "SELECT COALESCE(MAX(txn_id), 0) + 1 FROM changelog",
                    [],
                    |row| row.get(0),
                )
                .map_err(Error::from)?;
            let meta = WriteMeta {
                txn_id,
                actor,
                registry: Arc::clone(&registry),
            };
            let out = f(&Conn::new(&tx, &registry), &meta)?;
            tx.commit().map_err(Error::from)?;
            Ok(out)
        })?
    }

    /// Write a consistent copy of the database to `dest`, replacing it if it exists
    /// (design D8/D23). Runs on the writer thread, so no write is in flight during
    /// the copy and the destination reflects all committed state.
    ///
    /// # Errors
    /// Returns an error for an in-memory database, if `dest` is a `file:` URI or on a filesystem
    /// shared with another kernel, if `dest` resolves to the live database or one of its
    /// `-wal`/`-shm` siblings, if the vacuum fails, or if the finished backup cannot be renamed over
    /// `dest`.
    pub fn backup(&self, dest: impl AsRef<Path>) -> Result<()> {
        let Some(src) = self.path.clone() else {
            return Err(jkb_types::Error::Validation(
                "cannot back up an in-memory database".to_owned(),
            )
            .into());
        };
        let dest = dest.as_ref().to_path_buf();

        // `VACUUM INTO` names its file as SQL TEXT, which is UTF-8, so a destination that is not
        // valid UTF-8 cannot be expressed to it. Converting with `to_string_lossy` replaced each
        // invalid byte with U+FFFD and wrote the backup to that DIFFERENT path while reporting
        // success — the caller's file never appeared and a stranger one did. Refuse instead.
        // The temp path below is built FROM this string, so it needs no conversion of its own.
        let Some(dest_sql) = dest.to_str().map(str::to_owned) else {
            return Err(jkb_types::Error::Validation(format!(
                "backup destination {} is not valid UTF-8 — pick a UTF-8 path",
                dest.display()
            ))
            .into());
        };

        // A backup WRITES a database file, so it answers to the same rule as `db::open`: not on a
        // filesystem shared with another kernel, and never a `file:` URI (the bundled SQLite parses
        // `VACUUM INTO 'file:…'` as one). Without it, `jkb doctor --backup ~/.jkb/jkb.db` run in the
        // dev container renamed a fresh file over the HOST's live database — the comparison below
        // only knows this process's own `src` — while host processes kept committing to the
        // unlinked inode.
        crate::shared_fs::refuse(&dest)?;

        // Refuse to write over the live database, its `-wal`/`-shm` siblings included.
        //
        // `VACUUM INTO` refused any destination that already existed, which incidentally made
        // `jkb doctor --backup ~/.jkb/jkb.db` — one tab-completion away — impossible. Replacing
        // it with temp-and-rename so repeat backups work dropped that guarantee: the rename
        // would replace the open database file while this process's connection still held the
        // old inode, sending later commits to an unlinked file and leaving a foreign `-wal`
        // beside the new one, while printing "backup written" and exiting 0.
        //
        // Replacing a mechanism means inheriting the preconditions it was quietly enforcing.
        //
        // Both sides are resolved the same way — canonicalized when the file exists, raw
        // otherwise — because comparing a canonicalized path against a raw one passes for
        // exactly the case this refuses.
        let resolve = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let dest_resolved = resolve(&dest);
        for suffix in ["", "-wal", "-shm"] {
            let mut guarded = src.clone().into_os_string();
            guarded.push(suffix);
            if dest_resolved == resolve(Path::new(&guarded)) {
                return Err(jkb_types::Error::Validation(format!(
                    "refusing to back up over the live database at {} — pick another destination",
                    dest.display()
                ))
                .into());
            }
        }
        self.submit(move |conn| -> Result<()> {
            // `VACUUM INTO`, not checkpoint-then-copy.
            //
            // The old form ran `PRAGMA wal_checkpoint(TRUNCATE)` and then `fs::copy`d the main
            // database file alone. A checkpoint reports failure as a **row** with `busy = 1`
            // rather than an error, and `execute_batch` steps past rows — so a busy checkpoint
            // was silently ignored and the copy omitted every WAL frame not yet transferred.
            // The result opens cleanly and is missing recent commits, which is the worst
            // possible shape for a backup. Taking the write lock up front (IMMEDIATE) widened
            // that window, since a peer now holds it for a whole transaction.
            //
            // `VACUUM INTO` writes a complete, consistent database in one statement, reads
            // through the WAL rather than depending on it being drained, and errors instead of
            // half-succeeding.
            // `VACUUM INTO` refuses a destination that already exists, and `jkb doctor --backup
            // ~/.jkb/backup.db` — a fixed path, which is what the flag invites and what any cron
            // or pre-migration script uses — must keep working on the second run. `fs::copy`
            // overwrote, so inheriting the no-clobber rule would break every backup after the
            // first. Vacuum to a sibling temp file and rename over the destination: the rename is
            // atomic, so a failure part-way leaves the previous backup intact rather than a
            // truncated one.
            // The sibling name is UNIQUE per attempt, so two backups never write one file.
            //
            // A shared `<dest>.tmp` was tried first, guarded with `create_new` so a second
            // backup would be refused. That guard was inert: `VACUUM INTO` insists on creating
            // the file itself, so the claim had to be unlinked one line after it was taken, and
            // the `exists()` reclaim above it deleted a *live* claim rather than a stale one —
            // it excluded nothing in either direction. Exclusion was also the wrong goal.
            // Concurrent backups writing separate temp files each produce a complete, valid
            // database and the later rename simply wins; nobody can observe the half-written
            // file the shared path risked, and there is no lock to go stale and block every
            // future backup after a crash.
            //
            // The cost, stated precisely so it is not mistaken for a smaller one: a process
            // killed between the vacuum and the rename strands a full-size copy of the database,
            // and no later backup reclaims it — the fixed name was reclaimed by the next run.
            // Every other failure path cleans up (pinned by `a_failed_backup_cleans_up_its_temp
            // _file`), so the litter is bounded to SIGKILL and power loss, once per such event.
            //
            // It is deliberately not reclaimed. Every rule for deleting somebody else's temp
            // file is a liveness test — is that pid alive, is that file old enough — and the
            // fixed-name design already showed where that leads: its reclaim deleted a
            // *concurrent* backup's live file, which is the corruption this exists to prevent.
            // An age rule fails the same way on a slow vacuum over a large database. Naming it
            // `<dest>.<pid>.<n>.tmp` makes a stray recognizable and safe for a human to remove,
            // which is the most that can be done without guessing about another process.
            //
            // The pid alone is not enough: `Db` clones cheaply, so two threads of one process
            // can back up at once. An in-process counter separates those.
            //
            // APPENDED rather than `with_extension`, which replaces an extension and would
            // mangle a dated destination like `backup.db.2026-08-09`.
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let tmp_sql = format!(
                "{dest_sql}.{}.{}.tmp",
                std::process::id(),
                SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            );
            let tmp = PathBuf::from(&tmp_sql);
            // Cleaned up on every failure path, the rename included.
            let result = conn
                .execute("VACUUM INTO ?1", [&tmp_sql])
                .map_err(crate::Error::from)
                .and_then(|_| std::fs::rename(&tmp, &dest).map_err(crate::Error::from));
            if result.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            result
        })?
    }
}

#[cfg(test)]
mod tests {
    use super::Db;
    use crate::item::{upsert, NewItem};

    /// What a slow-statement observer was told of one statement.
    #[derive(Debug, Clone)]
    struct Seen {
        label: &'static str,
        sql: String,
        vm_steps: i64,
        fullscan_steps: i64,
        plan: Vec<String>,
    }

    /// An observer recording every statement it is told of, and what it recorded.
    fn recording() -> (
        std::sync::Arc<std::sync::Mutex<Vec<Seen>>>,
        impl Fn(&crate::SlowStatement<'_>) + Send + 'static,
    ) {
        let seen: std::sync::Arc<std::sync::Mutex<Vec<Seen>>> = std::sync::Arc::default();
        let sink = std::sync::Arc::clone(&seen);
        (seen, move |s: &crate::SlowStatement<'_>| {
            sink.lock().unwrap().push(Seen {
                label: s.label,
                sql: s.sql.to_owned(),
                vm_steps: s.vm_steps,
                fullscan_steps: s.fullscan_steps,
                plan: s.plan.to_vec(),
            });
        })
    }

    /// A job after every job before it, so an observer those jobs called (after their replies) has
    /// run.
    fn settled(db: &Db) {
        db.read(|_| Ok(())).unwrap();
    }

    /// A slow statement is reported under its job's label, as prepared — its placeholder, never the
    /// value bound to it — with its plan and the steps of that run (a second run of the cached
    /// statement reports its own, not the sum), and a statement under the threshold is not; the
    /// answer is the same.
    #[test]
    fn a_slow_statement_is_reported_by_label_without_its_values() {
        use std::time::Duration;
        const SQL: &str = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n \
                           WHERE i < 20000) SELECT count(*), ?1 FROM n";
        let db = Db::open_in_memory().unwrap();
        let (seen, observer) = recording();
        db.on_slow_statement(Duration::ZERO, observer).unwrap();
        let run = || {
            crate::activity::labelled("test.slow", || {
                db.read(|c| {
                    Ok(c.prepare_cached(SQL)?.query_row(["secret-value"], |r| {
                        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                    })?)
                })
                .unwrap()
            })
            .0
        };
        assert_eq!(run(), (20000, "secret-value".to_owned()));
        assert_eq!(run(), (20000, "secret-value".to_owned()));
        settled(&db);
        let seen = seen.lock().unwrap().clone();
        let hits: Vec<&Seen> = seen
            .iter()
            .filter(|s| s.sql.contains("WITH RECURSIVE n(i)"))
            .collect();
        assert_eq!(hits.len(), 2, "each run is reported: {seen:#?}");
        let hit = hits[0];
        assert_eq!(hit.label, "test.slow");
        assert!(hit.sql.contains("?1"), "{hit:?}");
        assert!(!hit.plan.is_empty(), "the plan is read: {hit:?}");
        assert!(hit.vm_steps > 20000, "{hit:?}");
        assert!(hit.fullscan_steps >= 0, "{hit:?}");
        // Its own run's work, not the cached statement's lifetime count.
        let second = hits[1];
        assert!(
            second.vm_steps > 0 && second.vm_steps <= hit.vm_steps * 3 / 2,
            "the second run's steps are its own: {hits:#?}"
        );
        assert!(
            !seen.iter().any(|s| s.sql.contains("secret-value")
                || s.plan.iter().any(|l| l.contains("secret-value"))),
            "{seen:?}"
        );

        // Under the threshold, nothing is reported.
        let (quiet, observer) = recording();
        db.on_slow_statement(Duration::from_hours(1), observer)
            .unwrap();
        db.read(|c| Ok(c.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))?))
            .unwrap();
        settled(&db);
        assert!(quiet.lock().unwrap().is_empty());
    }

    /// The observer is told after the job's caller has its answer: a caller never waits on it.
    #[test]
    fn the_slow_observer_runs_after_the_reply() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{mpsc, Arc, Mutex};
        use std::time::Duration;
        let db = Db::open_in_memory().unwrap();
        let (release, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let done = Arc::new(AtomicBool::new(false));
        let finished = Arc::clone(&done);
        db.on_slow_statement(Duration::ZERO, move |_| {
            let _ = held.lock().unwrap().recv_timeout(Duration::from_secs(30));
            finished.store(true, Ordering::SeqCst);
        })
        .unwrap();
        let started = std::time::Instant::now();
        let one = db
            .read(|c| Ok(c.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))?))
            .unwrap();
        assert_eq!(one, 1);
        assert!(
            !done.load(Ordering::SeqCst) && started.elapsed() < Duration::from_secs(20),
            "the answer waited on the observer"
        );
        // Released for each statement it may still be told of.
        for _ in 0..64 {
            let _ = release.send(());
        }
        settled(&db);
        assert!(done.load(Ordering::SeqCst));
    }

    /// Installing the slow observer leaves the plan audit on: they share the connection's one trace
    /// slot through its tracer, rather than each taking it.
    #[test]
    fn on_slow_statement_and_the_audit_share_the_trace_slot() {
        use std::time::Duration;
        const SCAN: &str = "SELECT id FROM changelog WHERE actor = ?1 AND entity_id = entity_id";
        let db = Db::open_in_memory().unwrap();
        let (seen, observer) = recording();
        db.on_slow_statement(Duration::ZERO, observer).unwrap();
        let reader = db.clone();
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            reader
                .read(|c| {
                    let n = c
                        .prepare_cached(SCAN)?
                        .query_map(["x"], |r| r.get::<_, i64>(0))?
                        .count();
                    Ok(n)
                })
                .unwrap()
        }));
        let message = caught
            .expect_err("the audit is still on")
            .downcast::<String>()
            .unwrap();
        assert!(message.contains("Scan on changelog"), "{message}");
        settled(&db);
        assert!(
            seen.lock().unwrap().iter().any(|s| s.sql == SCAN),
            "the observer is still on"
        );
    }

    /// A reader of a fresh file database, with its writer kept open beside it.
    fn file_reader() -> (tempfile::TempDir, Db, Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("jkb.db")).unwrap();
        let reader = db.reader().unwrap();
        (dir, db, reader)
    }

    /// A statement that never ends on its own.
    const FOREVER: &str =
        "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c";

    /// Run `f` on another thread and panic if it has not answered within a minute — a hang guard,
    /// never a timing assertion: a deadline that never fires fails here rather than hanging the
    /// suite.
    fn within_a_minute<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(std::time::Duration::from_mins(1))
            .expect("the read was not stopped within a minute")
    }

    /// A read past its deadline is stopped and answers `ReadTimeout` naming its op and budget; the
    /// next read on the same reader answers, and the reader is idle again.
    #[test]
    fn a_read_past_its_deadline_is_stopped_and_frees_its_connection() {
        use std::time::Duration;
        let (_dir, _db, reader) = file_reader();
        let r = reader.clone();
        let err = within_a_minute(move || {
            crate::activity::labelled("test.forever", || {
                crate::activity::read_deadline(Duration::from_millis(100), || {
                    r.read(|c| Ok(c.query_row(FOREVER, [], |row| row.get::<_, i64>(0))?))
                })
            })
            .0
        })
        .unwrap_err();
        assert!(
            matches!(
                err,
                crate::Error::ReadTimeout { op: "test.forever", budget } if budget == Duration::from_millis(100)
            ),
            "{err}"
        );
        assert!(err.to_string().contains("test.forever"), "{err}");
        let one: i64 = reader
            .read(|c| Ok(c.query_row("SELECT 1", [], |row| row.get(0))?))
            .unwrap();
        assert_eq!(one, 1);
        assert_eq!(reader.activity().snapshot().busy_for, None);
    }

    /// A closure that swallows its stopped statement and returns `Ok` still fails: a partial answer
    /// is never handed back as a whole one.
    #[test]
    fn a_closure_that_swallows_the_interrupt_still_fails() {
        use std::time::Duration;
        let (_dir, _db, reader) = file_reader();
        let err = within_a_minute(move || {
            crate::activity::read_deadline(Duration::from_millis(100), || {
                reader.read(|c| {
                    let swallowed = c.query_row(FOREVER, [], |row| row.get::<_, i64>(0)).ok();
                    Ok(swallowed.unwrap_or(0))
                })
            })
        })
        .unwrap_err();
        assert!(matches!(err, crate::Error::ReadTimeout { .. }), "{err}");
    }

    /// A deadline ends with its job: an unscoped read on the same reader after a stopped one runs
    /// to its end.
    #[test]
    fn a_deadline_ends_with_its_job() {
        use std::time::Duration;
        let (_dir, _db, reader) = file_reader();
        let r = reader.clone();
        let stopped = within_a_minute(move || {
            crate::activity::read_deadline(Duration::ZERO, || {
                r.read(|c| Ok(c.query_row(FOREVER, [], |row| row.get::<_, i64>(0))?))
            })
        });
        assert!(matches!(stopped, Err(crate::Error::ReadTimeout { .. })));
        let counted: i64 = reader
            .read(|c| {
                Ok(c.query_row(
                    "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c \
                     WHERE x < 2000000) SELECT count(*) FROM c",
                    [],
                    |row| row.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(counted, 2_000_000);
    }

    /// A deadline already past fails even a read too short to reach the progress handler: what
    /// the daemon's tests rely on to be deterministic.
    #[test]
    fn a_past_deadline_fails_even_a_short_read() {
        let (_dir, _db, reader) = file_reader();
        let err = crate::activity::read_deadline(std::time::Duration::ZERO, || {
            reader.read(|c| Ok(c.query_row("SELECT 1", [], |row| row.get::<_, i64>(0))?))
        })
        .unwrap_err();
        assert!(matches!(err, crate::Error::ReadTimeout { .. }), "{err}");
    }

    /// The writer ignores a deadline: a write is never stopped part way.
    #[test]
    fn the_writer_ignores_a_deadline() {
        let (_dir, db, _reader) = file_reader();
        let id = crate::activity::read_deadline(std::time::Duration::ZERO, || {
            db.write_txn("test", |c, m| {
                upsert(
                    c,
                    m,
                    &NewItem {
                        uid: "n:kept".to_owned(),
                        kind: "note".to_owned(),
                        content: Some("kept".to_owned()),
                        content_hash: None,
                        mime: None,
                    },
                )
            })
        })
        .unwrap();
        let content: String = db
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT content FROM items WHERE id = ?1",
                    [id.get()],
                    |row| row.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(content, "kept");
    }

    /// The bundled `SQLite` is built without memory statistics (`.cargo/config.toml`'s
    /// `LIBSQLITE3_FLAGS`): with them, every allocation takes one process-wide mutex, and the test
    /// suite spent most of its time queued on it. A build that lost the flag — the config moved, or
    /// an environment `LIBSQLITE3_FLAGS` that does not carry it — fails here rather than only
    /// getting slower.
    #[test]
    fn the_bundled_sqlite_keeps_no_memory_statistics() {
        let db = Db::open_in_memory().unwrap();
        let options: Vec<String> = db
            .read(|c| {
                let mut stmt = c.prepare("PRAGMA compile_options")?;
                let rows = stmt.query_map([], |r| r.get(0))?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            })
            .unwrap();
        assert!(
            options.iter().any(|o| o == "DEFAULT_MEMSTATUS=0"),
            "{options:?}"
        );
    }

    /// A dev build keeps its debuginfo in `.dwo` files beside each object (`.cargo/config.toml`'s
    /// `[profile.dev] split-debuginfo = "unpacked"`), which halved the jkb binary and each target
    /// pool's disk. Cargo leaves a test binary's `.dwo` files beside it in `deps/`, so a build that
    /// lost the setting has none there. Skipped, not failed, where the build was not meant to have
    /// them: a release build, or an environment override that turns split or debuginfo off.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_dev_profile_splits_debuginfo() {
        let overridden = |var: &str, off: &[&str]| {
            std::env::var(var).is_ok_and(|v| off.contains(&v.to_ascii_lowercase().as_str()))
        };
        let split_off = ["off", "packed"];
        let debug_off = ["0", "false", "none"];
        if !cfg!(debug_assertions)
            || overridden("CARGO_PROFILE_DEV_SPLIT_DEBUGINFO", &split_off)
            || overridden("CARGO_PROFILE_TEST_SPLIT_DEBUGINFO", &split_off)
            || overridden("CARGO_PROFILE_DEV_DEBUG", &debug_off)
            || overridden("CARGO_PROFILE_TEST_DEBUG", &debug_off)
        {
            eprintln!("skipped: not a dev build with split debuginfo");
            return;
        }
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_string_lossy().into_owned();
        let prefix = format!("{name}.");
        let dir = exe.parent().unwrap();
        let dwo = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.extension().is_some_and(|x| x == "dwo")
                    && p.file_name()
                        .is_some_and(|f| f.to_string_lossy().starts_with(&prefix))
            })
            .count();
        assert!(
            dwo > 0,
            "no {prefix}*.dwo beside {}: the dev profile lost `split-debuginfo = \"unpacked\"` \
             (set in .cargo/config.toml)",
            exe.display()
        );
    }

    /// The guard is asked under the write lock, not before taking it. `stale` starts its write while
    /// `newer` holds the lock mid-migration, and blocks; `newer` then commits the migration. Asked
    /// before the lock, `stale` would have read the old history, passed, and written after the
    /// migration committed — exactly the window the guard exists to close.
    #[test]
    fn the_schema_guard_is_asked_under_the_write_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jkb.db");
        let (newer, stale) = (Db::open(&path).unwrap(), Db::open(&path).unwrap());
        let future = crate::migrate::supported_version() + 1;
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let migrating = std::thread::spawn(move || {
            newer
                .write_txn("newer jkb", move |conn, _| {
                    conn.execute(
                        "INSERT INTO refinery_schema_history (version, name, applied_on, checksum) \
                         VALUES (?1, 'from_the_future', '2030-01-01T00:00:00Z', '0')",
                        [future],
                    )?;
                    locked_tx.send(()).unwrap();
                    // Long enough for `stale` to reach its own write and wait on the lock.
                    std::thread::sleep(std::time::Duration::from_millis(400));
                    Ok(())
                })
                .unwrap();
        });
        locked_rx.recv().unwrap();
        let err = stale.write_txn("stale", |_, _| Ok(())).unwrap_err();
        migrating.join().unwrap();
        assert!(matches!(err, crate::Error::SchemaNewer { .. }), "{err}");
    }

    /// A process opened before a newer jkb migrated the database stops WRITING — checked inside the
    /// write transaction, so no migration can land between the check and the write — and can still
    /// read. `PRAGMA user_version` would not do: it is stamped only after every migration finishes.
    #[test]
    fn a_write_after_a_newer_migration_is_refused_and_a_read_is_not() {
        let db = Db::open_in_memory().unwrap();
        let future = crate::migrate::supported_version() + 1;
        db.write_txn("newer jkb", move |conn, _| {
            conn.execute(
                "INSERT INTO refinery_schema_history (version, name, applied_on, checksum) \
                 VALUES (?1, 'from_the_future', '2030-01-01T00:00:00Z', '0')",
                [future],
            )?;
            Ok(())
        })
        .unwrap();
        let err = db.write_txn("stale", |_, _| Ok(())).unwrap_err();
        assert!(
            matches!(err, crate::Error::SchemaNewer { found, .. } if found == future),
            "{err}"
        );
        db.read(|conn| Ok(conn.query_row("SELECT 1", [], |r| r.get::<_, i64>(0))?))
            .expect("reads still work");
    }

    /// A backup to the same path twice must work — `jkb doctor --backup ~/.jkb/backup.db` is a
    /// fixed path, which is what the flag invites and what any cron or pre-migration script
    /// uses. `VACUUM INTO` refuses an existing destination, so inheriting its no-clobber rule
    /// would have broken every backup after the first.
    /// Two backups to the SAME destination at once, which is the scenario the unique temp name
    /// exists for. One `Db` cannot exercise it — `backup` runs on the writer thread, so two
    /// calls through one handle serialize — so this opens two handles, as two processes would
    /// (a cron backup meeting a manual one).
    ///
    /// The previous design vacuumed both to one shared `<dest>.tmp`, and whichever finished
    /// first renamed the OTHER's half-written file over the destination and reported success.
    /// The `create_new` claim meant to stop that was inert: `VACUUM INTO` insists on creating
    /// its own file, so the claim was unlinked one line after being taken. With a unique name
    /// per attempt each writes its own complete database and the later rename simply wins, so
    /// the destination is always a whole database, never a torn one.
    #[test]
    fn two_concurrent_backups_each_leave_a_whole_database() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("jkb.db");
        let db = Db::open(&src).unwrap();
        db.write_txn("t", |conn, meta| {
            upsert(
                conn,
                meta,
                &NewItem {
                    uid: "a".to_owned(),
                    kind: "note".to_owned(),
                    content: Some("hi".to_owned()),
                    content_hash: None,
                    mime: None,
                },
            )
            .map(|_| ())
        })
        .unwrap();

        let dest = dir.path().join("backup.db");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let handles: Vec<_> = (0..2)
            .map(|_| {
                // A separate handle, hence a separate writer thread and connection.
                let db = Db::open(&src).unwrap();
                let dest = dest.clone();
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    db.backup(&dest)
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap().expect("a concurrent backup failed");
        }

        // Whoever won, the destination is a complete, readable database carrying the row.
        let restored = Db::open(&dest).unwrap();
        let n: i64 = restored
            .read(|conn| Ok(conn.query_row("SELECT count(*) FROM items", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(n, 1, "the surviving backup is not a whole database");
        assert!(strays(dir.path()).is_empty(), "temp files were left behind");
    }

    /// A backup that fails after the vacuum must not strand its temp file. Renaming onto an
    /// existing directory is the failure the OS supplies for free; the point is the cleanup
    /// path, which is what bounds the litter to hard kills.
    #[test]
    fn a_failed_backup_cleans_up_its_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("jkb.db");
        let db = Db::open(&src).unwrap();

        // A directory cannot be replaced by a rename, so the vacuum succeeds and the rename does
        // not — exercising the arm between them.
        let dest = dir.path().join("backup.db");
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(dest.join("occupant"), b"x").unwrap();

        assert!(
            db.backup(&dest).is_err(),
            "backing up onto a directory should fail"
        );
        assert!(
            strays(dir.path()).is_empty(),
            "a failed backup stranded its temp file: {:?}",
            strays(dir.path())
        );
    }

    /// Every `<dest>.<pid>.<n>.tmp` sibling in `dir`. Litter is bounded to hard kills, so any
    /// stray after a completed call is a cleanup bug.
    fn strays(dir: &std::path::Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| {
                let name = e.ok()?.file_name().to_string_lossy().into_owned();
                let is_temp = std::path::Path::new(&name)
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("tmp"));
                (name.starts_with("backup.db.") && is_temp).then_some(name)
            })
            .collect()
    }

    /// `VACUUM INTO` takes its filename as UTF-8 text, so a non-UTF-8 destination cannot be
    /// expressed to it. The lossy conversion this replaces wrote the backup to a U+FFFD-mangled
    /// path and returned `Ok`; the caller's file never appeared. Refused, and nothing written.
    #[cfg(unix)]
    #[test]
    fn a_non_utf8_destination_is_refused_and_nothing_is_written() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("jkb.db")).unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let dest = out.join(std::ffi::OsStr::from_bytes(b"backup-\xff.db"));
        let err = db
            .backup(&dest)
            .expect_err("a non-UTF-8 destination must be refused");
        assert!(err.to_string().contains("not valid UTF-8"), "{err}");
        let written: Vec<_> = std::fs::read_dir(&out).unwrap().collect();
        assert!(written.is_empty(), "a refused backup wrote {written:?}");
    }

    #[test]
    fn backup_overwrites_an_existing_destination() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("jkb.db")).unwrap();
        db.write_txn("t", |conn, meta| {
            upsert(
                conn,
                meta,
                &NewItem {
                    uid: "n:1".to_owned(),
                    kind: "note".to_owned(),
                    content: Some("body".to_owned()),
                    content_hash: None,
                    mime: None,
                },
            )
            .map(|_| ())
        })
        .unwrap();

        let dest = dir.path().join("backup.db");
        db.backup(&dest).expect("first backup");
        db.backup(&dest).expect("second backup to the same path");

        // A leftover temp file from a killed run must never BLOCK a backup. It is deliberately
        // no longer reclaimed: temp names are unique per attempt, so nothing can safely delete
        // one (the reclaim that a fixed name allowed was deleting a *concurrent* backup's live
        // file, not a dead one). Litter is the accepted cost; a wedged backup is not.
        let stale = dir.path().join("backup.db.31337.0.tmp");
        std::fs::write(&stale, b"leftover from a killed backup").unwrap();
        db.backup(&dest)
            .expect("a stale temp file must not block a backup");

        // And a successful backup leaves no temp of its OWN behind — the property that actually
        // bounds the litter to crashes.
        let strays: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| {
                let name = e.ok()?.file_name().to_string_lossy().into_owned();
                let is_temp = std::path::Path::new(&name)
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("tmp"));
                (name.starts_with("backup.db.") && is_temp && name != "backup.db.31337.0.tmp")
                    .then_some(name)
            })
            .collect();
        assert!(
            strays.is_empty(),
            "a successful backup left its own temp file behind: {strays:?}"
        );

        // The backup is a real, readable database carrying the row.
        let restored = Db::open(&dest).unwrap();
        let n: i64 = restored
            .read(|conn| Ok(conn.query_row("SELECT count(*) FROM items", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(n, 1, "the backup must contain the committed row");
        assert!(
            !dir.path().join("backup.db.tmp").exists(),
            "the temp file must not survive a successful backup"
        );
    }

    /// Backing up ONTO the live database must be refused. `VACUUM INTO` used to make this
    /// impossible by refusing any existing destination; temp-and-rename removed that, so the
    /// precondition has to be stated rather than inherited.
    #[test]
    fn a_backup_to_a_uri_is_refused_before_anything_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("jkb.db")).unwrap();
        let err = db
            .backup("file:/nonexistent/backup.db")
            .expect_err("VACUUM INTO would parse a file: destination as a URI");
        assert!(matches!(err, crate::Error::UriPath { .. }), "{err}");
    }

    #[test]
    fn a_uri_database_is_refused_by_db_open_itself() {
        // Behavioural, not a text scan: a commented-out or discarded refusal inside `db::open`
        // satisfies a search for the call, and this does not.
        let Err(err) = Db::open("file:/nonexistent/jkb.db") else {
            panic!("a file: URI must not open");
        };
        assert!(matches!(err, crate::Error::UriPath { .. }), "{err}");
    }

    #[test]
    fn backup_refuses_to_overwrite_the_live_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jkb.db");
        let db = Db::open(&path).unwrap();
        for dest in [path.clone(), dir.path().join("jkb.db-wal")] {
            let err = db.backup(&dest).unwrap_err().to_string();
            assert!(
                err.contains("live database"),
                "must refuse {}: {err}",
                dest.display()
            );
        }
        assert!(path.exists(), "the database must still be there");
    }

    #[test]
    fn concurrent_writers_never_hit_sqlite_busy() {
        let db = Db::open_in_memory().unwrap();
        let mut handles = Vec::new();
        for writer in 0..8 {
            let db = db.clone();
            handles.push(std::thread::spawn(move || {
                for i in 0..50 {
                    let uid = format!("w{writer}:i{i}");
                    db.write_txn("test", move |conn, meta| {
                        upsert(
                            conn,
                            meta,
                            &NewItem {
                                uid,
                                kind: "note".to_owned(),
                                content: Some("x".to_owned()),
                                content_hash: None,
                                mime: None,
                            },
                        )
                    })
                    .expect("write should succeed via the serialized writer");
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }

        let count = db
            .read(|conn| {
                Ok(conn.query_row("SELECT count(*) FROM items", [], |r| r.get::<_, i64>(0))?)
            })
            .unwrap();
        assert_eq!(count, 400);
    }

    #[test]
    fn backup_writes_a_readable_copy() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("jkb.db");
        let db = Db::open(&src).unwrap();
        db.write_txn("t", |conn, meta| {
            upsert(
                conn,
                meta,
                &NewItem {
                    uid: "a".to_owned(),
                    kind: "note".to_owned(),
                    content: Some("hi".to_owned()),
                    content_hash: None,
                    mime: None,
                },
            )
        })
        .unwrap();

        let dest = dir.path().join("backup.db");
        db.backup(&dest).unwrap();

        let copy = Db::open(&dest).unwrap();
        let count = copy
            .read(|conn| {
                Ok(conn.query_row("SELECT count(*) FROM items", [], |r| r.get::<_, i64>(0))?)
            })
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn backup_of_in_memory_is_rejected() {
        let db = Db::open_in_memory().unwrap();
        assert!(db.backup("unused.db").is_err());
    }

    #[test]
    fn cloud_sync_warning_flags_sync_folders() {
        use std::path::Path;
        assert!(super::cloud_sync_warning(Path::new("/Users/x/Dropbox/jkb/jkb.db")).is_some());
        assert!(super::cloud_sync_warning(Path::new("/Users/x/repos/jkb/jkb.db")).is_none());
    }
}
