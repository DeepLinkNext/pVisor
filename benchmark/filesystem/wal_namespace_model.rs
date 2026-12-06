//! Standalone harness for the namespace model shared with RNGK.

#[path = "../../pvisor-kernel/kernel/core/src/fs/fs_impls/virtiofs/wal_namespace.rs"]
mod implementation;

pub use implementation::*;
