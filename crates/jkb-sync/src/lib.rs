//! Bidirectional `file://` sync (design D3/D24/D25, Section 11).
//!
//! Reconciles bound files with items through a pluggable [`SyncSerializer`]. One ships:
//! [`DocumentSerializer`] (one file ⇄ one item); the `tasks` serializer is retired, and a mount
//! still naming it reads and writes nothing ([`Error::Retired`]). [`sync`] is a one-shot
//! reconcile over a mount; [`watch`] reacts to filesystem changes with debounce. Direction
//! (import / export / converge / conflict) is
//! decided per file from its `_sys/sync` journal row, by comparing the disk bytes and the
//! KB render each against the last-settled **base** — never against each other — and
//! honouring the mount's `sync_mode` and `conflict_policy`. Every reconcile is one
//! audited transaction.
//!
//! Open the database with `jkb-index`'s registrar as usual
//! (`Db::open_with(path, &[jkb_index::register], jkb_core::EXTENSIONS)`); sync itself needs no
//! `SQLite` extensions.

mod engine;
mod error;
pub mod lifecycle;
mod serializers;
mod watch;

pub use engine::{
    backing_dir, file_uri, sync, sync_kb_changes, sync_paths, sync_targets, sync_with_policy,
    FileResult, FlaggedJudgements, Outcome, SyncReport, SyncTargets,
};
pub use error::{Error, Result};
pub use serializers::{resolve, DocumentSerializer, SyncDoc, SyncItem, SyncSerializer, AVAILABLE};
pub use watch::{is_read_only, watch, watch_all};
