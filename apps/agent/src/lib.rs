//! Process entry for the pVisor coding agent companion.
#![deny(missing_docs)]
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

pub mod api;
mod application;
#[cfg(unix)]
mod cli;
#[cfg(unix)]
mod delegate;
#[cfg(unix)]
#[path = "../../shared/installation.rs"]
mod installation;
#[cfg(unix)]
mod native;
