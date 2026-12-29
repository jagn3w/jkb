//! The land runner's trust base: [`trust`] (which paths the runner may touch, and how it opens them)
//! and [`jail`] (every jail it builds, and every program it starts). The runner itself lives in
//! `jkb-land`, which may do none of that on its own — its clippy configuration refuses every std call
//! that opens, stats, removes or spawns, and this crate is its only dependency that can.

#![forbid(unsafe_code)]

pub mod git;
pub mod jail;
pub mod trust;
