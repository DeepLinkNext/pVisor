//! Embeddable Linux FUSE overlay for pVisor.
//! All public contracts are exposed through [`api`]; FUSE adapters stay private.
#![deny(missing_docs)]
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

pub mod api;
#[cfg(target_os = "linux")]
mod cache;
#[cfg(target_os = "linux")]
mod dispatch;
#[cfg(target_os = "linux")]
mod fs;
mod mount;
mod observation;
