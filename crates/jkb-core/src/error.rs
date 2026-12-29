//! `jkb-core`'s error type.
//!
//! Wraps the external failures core touches (`rusqlite`, `refinery`) and the
//! shared [`jkb_types::Error`]. Each library crate owns an error like this; the
//! binary edge collapses them into user-facing messages with `anyhow`.

use thiserror::Error;

/// Errors surfaced by `jkb-core`.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
    /// A `SQLite`/`rusqlite` failure.
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),

    /// A schema migration failed to apply.
    #[error("migration: {0}")]
    Migration(#[from] refinery::Error),

    /// This build's embedded migrations are misnumbered: two share a version, the versions skip
    /// one, or they do not start at 1 ([`crate::migrate::check_numbering`]). Refused before refinery
    /// runs, with a message naming the files and the number to use. A tuple of the message on
    /// purpose, so a test's `unwrap` panic quotes both file names in its first line.
    #[error("migration numbering: {0}")]
    MigrationNumbering(String),

    /// The database was migrated by a newer jkb: its schema is past every migration this build has.
    /// Refused before refinery runs at open, so the caller can tell "upgrade jkb" from a broken
    /// migration, and by every write transaction after it.
    #[error(
        "the database is at {} {found} and this jkb knows only up to {supported}; it was \
         migrated by a newer jkb — run that one",
        schema_noun(sequence)
    )]
    SchemaNewer {
        /// The database's highest applied migration, from refinery's history table (not
        /// `PRAGMA user_version`, which is stamped only after every migration finishes).
        found: i64,
        /// The newest version this build's migrations produce.
        supported: i64,
        /// Whose migration sequence is newer: `"kernel"`, or an extension's name.
        sequence: &'static str,
    },

    /// A shared-vocabulary error from [`jkb_types`].
    #[error(transparent)]
    Types(#[from] jkb_types::Error),

    /// A filesystem error (e.g. during backup).
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),

    /// A message-queue operation was refused ([`crate::mq`]).
    #[error(transparent)]
    Queue(#[from] jkb_types::QueueError),

    /// A read ran past the time budget its caller set ([`crate::activity::read_deadline`]) and its
    /// connection stopped it. Whatever the read's closure returned is discarded, so a partial answer
    /// is never handed back as a whole one. Nothing was written.
    #[error(
        "{op} ran past its {} s read budget and was stopped; nothing was changed. Retrying at once \
         will take as long",
        budget.as_secs_f64()
    )]
    ReadTimeout {
        /// The label of the job that was stopped ([`crate::activity::labelled`]): an op's name.
        op: &'static str,
        /// The budget it ran past.
        budget: std::time::Duration,
    },

    /// The background writer thread has stopped, so the request cannot be served.
    #[error("database writer has stopped")]
    WriterClosed,

    /// The database would live on a filesystem shared with another kernel, where `SQLite`'s locks
    /// and wal-index do not hold (design r3.2 H1).
    #[error(
        "refusing to open a database: {} is on a {kind} filesystem shared with another kernel, \
         where SQLite's locks and WAL index do not work: measured, a process on each side \
         corrupted a database within 38 commits (.container/sqlite-share-probe.py). Use a database \
         on a local disk (set JKB_DB or --db), or reach the host's knowledge base through its daemon",
        path.display()
    )]
    SharedFilesystem {
        /// The path whose filesystem was judged: the directory that would hold the database, or
        /// the database file or one of its `-wal`/`-shm`/`-journal` siblings.
        path: std::path::PathBuf,
        /// Which shared filesystem it is.
        kind: &'static str,
    },

    /// The database path is a `file:` URI, which the bundled `SQLite` parses as a URI whatever the
    /// open's flags — so no path guard can judge what it names (design r3.2 H1).
    #[error(
        "refusing to open {}: jkb opens database PATHS, never `file:` URIs (SQLite would parse it as \
         a URI and open whatever it names, past the shared-filesystem guard)",
        path.display()
    )]
    UriPath {
        /// The rejected string.
        path: std::path::PathBuf,
    },

    /// Whether the database's directory is on a shared filesystem could not be established.
    #[error("cannot tell what filesystem {} is on ({reason}); refusing to open a database there", path.display())]
    FilesystemUnknown {
        /// The path that was asked about: the database path as given, or one resolved from it.
        path: std::path::PathBuf,
        /// Why `statfs` failed.
        reason: String,
    },

    /// A write made against a read that no longer holds: what it was based on changed since (a
    /// replace whose expected content is not the current one). Nothing was written; re-read and
    /// retry.
    #[error("stale: {0}")]
    Stale(String),

    /// A task filed under a plan step — a sprint, as people are shown it — that already holds
    /// [`crate::plan::SPRINT_OPEN_CAP`] open tasks, with no reason given
    /// ([`crate::plan::check_step_capacity`]). Nothing was written. A sprint is a small,
    /// finishable batch of related work; one that only accumulates cannot be prioritized. The
    /// remedies are a better-matching sprint, a new sprint in the same milestone (a plan, shown as
    /// a milestone), or a recorded reason.
    #[error(
        "sprint `{step_uid}` (`{step_text}`, in milestone `{plan_title}`) already holds {open} \
         open tasks (cap {cap}). File it under the sprint it belongs to (`jkb task \
         suggest-sprint \"<title>\"`), add a sprint to the milestone (`jkb design milestone \
         sprint {plan_uid} <text>`, or split this one with `jkb design milestone split \
         {step_uid}`), or give `--over-cap <why>`"
    )]
    StepFull {
        /// The full step's uid.
        step_uid: String,
        /// The full step's text (its first line).
        step_text: String,
        /// The uid of the plan it is a step of (empty for a step no plan holds).
        plan_uid: String,
        /// That plan's title (its first line).
        plan_title: String,
        /// How many open tasks are filed directly under it.
        open: usize,
        /// The cap it is at.
        cap: usize,
    },

    /// A schema migration left the database with dangling foreign-key references
    /// (detected by the post-migration `foreign_key_check`).
    #[error("migration left {0} foreign-key violation(s); database integrity check failed")]
    ForeignKeyViolation(usize),

    /// A refusal from the extension contract (`extension`): a malformed extension set, or a
    /// database holding data or history of an extension it was not opened with.
    #[error("extension: {0}")]
    Extension(String),
}

/// "schema" for the kernel's sequence, "`<name>` schema" for an extension's, so the kernel's
/// message reads as it always has.
fn schema_noun(sequence: &str) -> String {
    if sequence == crate::extension::KERNEL.name {
        "schema".to_owned()
    } else {
        format!("`{sequence}` schema")
    }
}

/// Convenience alias: `Result<T>` is `Result<T, jkb_core::Error>`.
pub type Result<T> = std::result::Result<T, Error>;
