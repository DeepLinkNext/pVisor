//! Operation contracts and external interaction definitions for pVisor, Gateway, OverlayFS, and OverlayNet.
//!
//! Operation requests, placements, outcomes, authorization policies, Session controls, and
//! Unix file publication and JSONL capture share this crate. Runtime drivers own execution.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

#[cfg(unix)]
pub mod audit;

pub mod cpu;
pub mod execution;
mod file_access;
pub mod guest_kernel;
pub mod host_protocol;
pub mod memory;
pub mod network;
pub mod operation;
pub mod overlay;
#[cfg(unix)]
pub mod persistence;
pub mod policy;
pub mod session;
mod time;
#[cfg(unix)]
pub mod trace;

pub use execution::*;
pub use overlay::*;
pub use policy::*;
pub use time::unix_now_ms;

pub use network::{NetworkConfig, NetworkMode, NetworkPolicy};
pub use session::*;

pub mod gateway;

pub use operation::{
    Operation, OperationDecision, OperationKind, OperationObservation, Outcome, Placement,
    VmMemory, VmState,
};
