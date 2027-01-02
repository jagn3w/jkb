//! The durable source of truth: the `SQLite`-backed virtual filesystem.
//!
//! All access goes through [`Db`], a cheap-to-clone handle backed by a single
//! writer thread (design D8). Repositories are plain functions over a connection
//! (see [`ns`], [`item`], [`placement`], [`edge`], [`tag`], [`binding`],
//! [`mount`], [`task`], [`undo`]) composed inside [`Db::read`] / [`Db::write_txn`].

/// A data-free mirror of an enum whose variants carry data: one unit variant per variant, and
/// `ALL`, generated from the same list so it cannot miss one. The enum maps onto it with an
/// exhaustive `shape()` and back with `sample()`, so a test can take one value of every variant
/// (the layering pins prepare each variant's statement this way). Defined above the `mod` list,
/// so it is in textual scope in every module.
#[cfg(test)]
macro_rules! shapes {
    ($(#[$m:meta])* $name:ident { $($(#[$vm:meta])* $v:ident),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub(crate) enum $name { $($(#[$vm])* $v,)+ }
        impl $name {
            /// Every shape, from the one list the enum is generated from.
            pub(crate) const ALL: &'static [Self] = &[$(Self::$v,)+];
        }
    };
}

mod changelog;
mod db;
mod error;
mod migrate;
mod shared_fs;
mod store;
mod tracer;

pub mod activity;
pub mod assignments;
pub mod autonomy;
pub mod binding;
pub mod blob;
pub mod board;
pub mod branch_history;
pub mod check_run;
pub mod ci_ledger;
pub mod claim;
pub mod claude_session;
pub mod containment;
pub mod design;
pub mod dsl;
pub mod edge;
pub mod exec;
pub mod exec_delivery;
pub mod extension;
pub mod host;
pub mod id_sequence;
pub mod ingestion;
pub mod investigation;
pub mod item;
pub mod land_profile;
pub mod land_scrub;
#[cfg(test)]
mod layering;
pub mod lease;
pub mod lifecycle;
pub mod location;
pub mod message_board;
pub mod mount;
pub mod mq;
pub mod nofollow;
pub mod notify;
pub mod ns;
pub mod nstype;
pub mod onboard;
pub mod operator_notice;
pub mod placement;
pub mod plan;
#[cfg(any(test, feature = "plan-audit"))]
pub(crate) mod plan_audit;
pub mod protected;
pub mod query;
pub mod queue;
pub mod removal;
pub mod repo_forge;
pub mod retire;
pub mod reviews;
pub mod roles;
pub mod session_gate;
pub mod sql;
pub mod staging;
pub mod sync_state;
pub mod tag;
pub mod task;
pub mod timeline;
pub mod trace;
pub mod transition;
pub mod undo;
pub mod view;
pub mod work_floor;
pub mod work_state;
pub mod workflow;

pub use error::{Error, Result};
pub use extension::{Conn, Extension, Registry};
pub use migrate::{
    applied_version as applied_schema_version, refuse_newer as refuse_newer_schema,
    supported_version as supported_schema_version,
};
pub use store::{cloud_sync_warning, Db, ExtensionRegistrar, WriteMeta};
pub use tracer::SlowStatement;

/// Every in-tree extension, listed once. [`Db::open`] and [`Db::open_in_memory`] open with these;
/// a caller of [`Db::open_with`] passes this list beside its `SQLite` registrars. Naming an
/// extension pulls in what it requires, so listing all of them only states the set.
pub static EXTENSIONS: &[&Extension] = &[
    &mq::EXTENSION,
    &design::EXTENSION,
    &task::EXTENSION,
    &claude_session::EXTENSION,
    &exec::EXTENSION,
];

/// The registry of [`EXTENSIONS`], built and validated once per process: the list is compiled in,
/// so its verdict cannot change while the process runs. It is the registry every binary opens the
/// real database with, for a client that resolves a registered name (a namespace type) with no
/// database open, as a remote CLI does.
///
/// # Errors
/// [`Error::Extension`] if the in-tree list is not a valid set, which every test would catch.
pub fn in_tree_registry() -> Result<std::sync::Arc<Registry>> {
    in_tree_cell().clone().map_err(Error::Extension)
}

/// The process's one verdict on [`EXTENSIONS`], which [`in_tree_registry`] hands out.
fn in_tree_cell() -> &'static std::result::Result<std::sync::Arc<Registry>, String> {
    static REGISTRY: std::sync::OnceLock<std::result::Result<std::sync::Arc<Registry>, String>> =
        std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| {
        Registry::new(EXTENSIONS)
            .and_then(|r| r.knowing(EXTENSIONS))
            .map(std::sync::Arc::new)
            .map_err(|e| match e {
                Error::Extension(message) => message,
                other => other.to_string(),
            })
    })
}

/// [`in_tree_registry`] borrowed for the life of the process, for a test's `Conn::for_test`.
#[cfg(test)]
pub(crate) fn in_tree_registry_ref() -> &'static Registry {
    in_tree_cell()
        .as_ref()
        .expect("the in-tree registry is valid")
}

/// Open `path` with `extensions` (a subset of [`EXTENSIONS`]) under a registry that knows the
/// whole build, as the distribution's own open does, so a refusal names the extension a table
/// belongs to.
#[cfg(test)]
pub(crate) fn open_knowing(
    path: &std::path::Path,
    extensions: &[&'static Extension],
) -> Result<Db> {
    Db::open_registered(
        path,
        std::sync::Arc::new(Registry::new(extensions)?.knowing(EXTENSIONS)?),
    )
}

/// This crate's directory, read at run time from the `CARGO_MANIFEST_DIR` that `cargo test` sets.
///
/// Not the compile-time `env!` form: the build directory is shared across checkouts, so a test
/// binary compiled in one worktree is reused by another, and a baked path keeps naming the first
/// one — after that worktree is deleted, every test reading a repo file through it fails `NotFound`.
#[cfg(test)]
pub(crate) fn manifest_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo test sets CARGO_MANIFEST_DIR"),
    )
}

/// A file of the repository, by its path from the repository root: the one way this crate's tests
/// read outside its directory. Pass a string literal: `dev-scripts.test.sh` case22 reads every call
/// and holds `crates/fast-tier-inputs` to them, so the fast tier tests this crate when one changes.
#[cfg(test)]
pub(crate) fn repo_file(path: &str) -> std::path::PathBuf {
    manifest_dir().join("../..").join(path)
}

/// The `crates/` directory, for a test that walks every crate's source. Only a crate the fast tier
/// tests on every change may define this (`_GATE_SCANS_EVERY_CRATE` in `scripts/lib.sh`), which
/// is why it is named rather than spelled `manifest_dir().join("..")`.
#[cfg(test)]
pub(crate) fn crates_scan() -> std::path::PathBuf {
    manifest_dir().join("..")
}

/// Refuse a path on a filesystem shared with another kernel — the rule `Db::open` applies to a
/// database, offered for the other file whose writer must be the host: `jkb serve`'s token, which
/// the dev container sees through the `~/.jkb` bind. A daemon started in the container would
/// otherwise overwrite the host daemon's live token and lock every client out.
///
/// # Errors
/// As the database refusal: [`Error::UriPath`], [`Error::SharedFilesystem`], or
/// [`Error::FilesystemUnknown`] when the filesystem cannot be established.
pub fn refuse_shared_filesystem(path: &std::path::Path) -> Result<()> {
    shared_fs::refuse(path)
}

/// No test in the workspace reads a repo file through the compile-time manifest directory. Each
/// crate's tests call its `manifest_dir()`; this keeps a new test from reaching for `env!` instead,
/// which passes in the checkout that compiled it and fails only in the land gate of another.
#[cfg(test)]
mod manifest_dir_tests {
    #[test]
    fn no_source_bakes_in_the_manifest_directory() {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|n| n == "target") {
                        continue;
                    }
                    walk(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        let mut files = Vec::new();
        walk(&super::crates_scan(), &mut files);
        assert!(
            files.len() > 50,
            "scanned {} files; the walk is broken",
            files.len()
        );
        // Assembled, so this file does not match its own needle.
        let needle = format!("env!(\"{}_{}\")", "CARGO", "MANIFEST_DIR");
        let baked: Vec<_> = files
            .iter()
            .filter(|f| std::fs::read_to_string(f).unwrap().contains(&needle))
            .collect();
        assert!(
            baked.is_empty(),
            "read the run-time CARGO_MANIFEST_DIR (the crate's `manifest_dir()`), not {needle}: {baked:?}"
        );
    }
}
