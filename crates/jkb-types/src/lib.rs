//! Shared vocabulary for jkb: newtype IDs, enums, the core trait seams, and the
//! shared error type.
//!
//! This crate is deliberately dependency-light (`serde`, `serde_json`, `thiserror`, `blake3`, and
//! the dependency-free `jkb-fsm`) so every other crate can share one set of types without pulling in
//! heavy implementations. It does no I/O, which is why the land runner's crate (`jkb-land`) may
//! depend on it. `jkb-fsm` is here because [`TaskStatus`] *is* a lifecycle state and
//! implementing [`jkb_fsm::State`] for it must live beside the enum — a parallel state enum in
//! `jkb-core` would be a fourth copy of the same five strings.

mod agent;
mod branches;
mod catalog;
pub mod check;
mod enums;
mod error;
pub mod exec;
pub mod forge;
mod fts;
mod gate;
pub mod grant;
pub mod harness;
mod id;
pub mod queue;
pub mod self_approval;
pub mod trace;
mod traits;

pub use agent::{is_session_id, is_session_id_byte, AgentId, Liveness, MAX_SESSION_ID_BYTES};
pub use branches::{is_default_trunk, ref_problem, DEFAULT_TRUNKS};
pub use catalog::{check_version_drift, ensure_compatible, CatalogIdentity, VersionDrift};
pub use enums::{
    ConflictPolicy, EdgeType, NamespaceKind, PlacementRole, Resolution, SyncMode, TaskStatus,
};
pub use error::{Error, Result};
pub use fts::fts5_match_expr;
pub use gate::{Gate, SessionGate};
pub use id::{EdgeId, ItemId, NamespaceId, Uid};
pub use queue::QueueError;
pub use self_approval::SelfApproval;
pub use traits::Embedder;
