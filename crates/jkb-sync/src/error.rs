//! `jkb-sync`'s error type.
//!
//! Bridges the failures the sync engine touches — `jkb-core` (DB/repos), the shared
//! [`jkb_types::Error`], filesystem I/O, glob compilation, and the file watcher.
//! Conflicts are **not** errors: they are reported as an [`crate::Outcome`].

use thiserror::Error;

/// Errors surfaced by `jkb-sync`.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
    /// A failure from `jkb-core` (database, repositories, transactions).
    #[error(transparent)]
    Core(#[from] jkb_core::Error),

    /// A shared-vocabulary error (validation, not-found, …).
    #[error(transparent)]
    Types(#[from] jkb_types::Error),

    /// A direct `SQLite` error from the engine's inline reconciliation queries.
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),

    /// A filesystem read/write failure while syncing a file.
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),

    /// An include/exclude glob failed to compile.
    #[error("glob: {0}")]
    Glob(#[from] globset::Error),

    /// The filesystem watcher failed.
    #[error("watch: {0}")]
    Watch(#[from] notify::Error),

    /// The mount's serializer is retired ([`jkb_core::mount::RETIRED_SERIALIZERS`]): nothing was
    /// read or written, and `jkb doctor --fix` unbinds the mount.
    #[error("{}", retired_message(mount, serializer))]
    Retired {
        /// The mount's namespace path.
        mount: String,
        /// The retired serializer it names.
        serializer: String,
    },
}

/// The refusal a sync of a mount naming a retired serializer fails with.
fn retired_message(mount: &str, serializer: &str) -> String {
    let (since, why) = jkb_core::mount::retired(serializer).map_or(("", ""), |r| (r.since, r.why));
    format!(
        "mount {mount} uses the {serializer} serializer, retired {since} ({why}); nothing was \
         read or written. jkb doctor lists every such mount and jkb doctor --fix unbinds them"
    )
}

/// Convenience alias: `Result<T>` is `Result<T, jkb_sync::Error>`.
pub type Result<T> = std::result::Result<T, Error>;
