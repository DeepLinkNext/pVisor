//! pVisor — embeddable execution runtime and durable Session service.
//!
//! Hosts call [`PVisor::start_session`] directly; pVisor assembles execution, control,
//! network, filesystem, and the optional internal Gateway driver.

#![cfg_attr(all(target_os = "macos", target_arch = "x86_64"), allow(dead_code))]

#[cfg(test)]
extern crate self as pvisor;
#[cfg(all(test, target_os = "linux"))]
#[path = "../../../tests/apply_fixture.rs"]
mod apply_fixture;
#[cfg(test)]
#[path = "../../../tests/execution_fixture.rs"]
mod execution_fixture;

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[doc(hidden)]
pub mod environment_snapshot;
mod runtime;
pub use runtime::execution::{
    Execution, ExecutionProgress, ExecutionSnapshot, Session, SessionKind, SessionState,
    StatusState, TaskLaunch, TaskProfile,
};
pub mod execution_context;
mod startup_profile;
pub use execution_context::ExecutionContext;
pub use runtime::VmNetworkAttachment;
mod execution_inputs;
pub use execution_inputs::GuestOverlay;
pub use pvisor_core::{VmExecutionInputs, VmStageStdio};

mod config;
#[doc(hidden)]
pub mod diagnostics;
/// Rootless container VM lifecycle and image catalog.
pub mod docker;
mod env;
mod executor;
mod image;
#[cfg(any(target_os = "macos", all(target_os = "linux", target_arch = "x86_64")))]
pub mod node;
pub mod ram_backing;

#[doc(hidden)]
pub use executor::sandbox;
#[cfg(unix)]
pub use image::cache;
mod util;

pub use config::{
    BaseReference, FilesystemMode, GatewayMode, GatewaySettings, NetworkDriverConfig,
    OverlayFsCommit, OverlayFsSettings, OverlayNetMode, OverlayNetPolicy, OverlayNetSettings,
    PVisorConfig, PeerNetworkSettings, PreparedBase, SessionConfig, TaskExecutorKind, TaskPolicy,
    TaskSettings, TaskStdio, VmSettings,
};
#[cfg(feature = "gateway")]
pub use config::{CooperativeModelWait, GatewayDriverConfig, ModelWaitRounds};
pub use executor::process::ProcessExecutor;
#[cfg(target_os = "linux")]
pub use executor::vm::CpuQosGroup;
/// Dispatch synchronous self-exec internal modes before creating a Tokio runtime,
/// starting threads, or parsing CLI arguments.
///
/// On supported VM targets, this handles image access, the Linux CPU QoS anchor,
/// restore-RAM watchdog/server modes, and the pvisor-vm runner. Return from `main`
/// when it returns `true`; `false` means normal startup should continue. On Intel
/// macOS, the VM stub returns `false` without dispatching these modes.
pub use executor::vm::run_internal_if_requested as run_krun_internal_if_requested;
#[cfg(target_os = "linux")]
pub use executor::vm::sample_supervisor_memory;
pub use executor::vm::{VmExecutor, WarmRootAssignment};
pub use executor::{Executor, ExecutorOutput};
#[cfg(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64"))]
pub use image::oci::guest_index::{attach_stage_pack, attach_writable_stage, mapped_stage_pack};
pub use pvisor_core::host_protocol::{
    HostExecutionResult, HostVmCommand, SESSION_CONTROL_MAX_FRAME_BYTES, SESSION_CONTROL_VERSION,
    SessionControlError, SessionControlErrorCode, SessionControlRequest, SessionControlResponse,
    SessionTarget,
};
pub use pvisor_core::overlay::StageDurability;
pub use pvisor_core::{
    ControlController, ControlDecision, ControlEffect, ControlReason, ControlRequest, NetworkGuard,
    NetworkHostRule, NetworkRule, PolicyControlController, host_matches, is_public_egress_ip,
    normalize_host, parse_network_rule,
};
pub use pvisor_core::{
    Operation, OperationDecision, OperationKind, OperationObservation, Outcome, Placement,
};
#[cfg(feature = "gateway")]
pub use pvisor_gateway::model_wait::ModelStreamBuffer;
#[cfg(feature = "gateway")]
pub use pvisor_gateway::{ModelEvent, ModelEventKind};
pub use runtime::admission::{ExecutionHandle, PVisor, PVisorBuilder, PVisorError};
pub use runtime::bundle::{
    BundleArtifact, BundleExecution, EXECUTION_BUNDLE_FILENAME, EXECUTION_BUNDLE_SCHEMA_VERSION,
    ExecutionBundle, FilesystemSummary, NetworkSummary, ResourceSummary, SafetySummary,
};
pub use runtime::checkpoint::{
    CHECKPOINTS_DIR, CheckpointConsistency, LogicalCheckpoint, WorkspaceCheckpointKind,
    create_logical_checkpoint, latest_logical_checkpoint, restore_logical_checkpoint,
};
#[cfg(unix)]
pub use runtime::host_transport;
#[cfg(unix)]
pub use runtime::instance_control::exchange as host_vm_exchange;
pub use runtime::session_service;
#[cfg(feature = "lsm-stage")]
pub use runtime::stage_history::{
    ExecutionRevision, StageBranch, StageEdit, StageHistory, StageMetadata, StagePack,
    StageRevision,
};
pub use runtime::{
    ChangeEntry, ChangeEntryType, ChangeKind, ExecutionOverlayHint, ImplantPlan, OverlayHint,
    SessionLineage,
};
pub use util::unix_now_ms;

#[doc(hidden)]
pub use runtime::{
    ExecutionRecord, ExecutionRecordState, SessionDirectoryLock, control_observations,
};

// Explicit frontend/embedding APIs; runtime implementation stays private.
pub use config::{FilesystemAccessLevel, FilesystemAccessRule, FilesystemMount};
/// Result envelope for caller-supplied prepared JSON SessionSpecs.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelegatedSessionOutput {
    /// Completed task, including the Session ID and the selected Execution ID.
    pub result: pvisor_core::ExecutionResult,
}
pub use executor::process::landlock_only_runtime_available;
#[cfg(target_os = "linux")]
pub use executor::process::{check_host_scratch, rootless_runtime_available};
pub use runtime::{
    ApplySelection, ReadOnlyOverlayMount, SessionLookupError, control_mount_inspect, control_ping,
    control_unmount_inspect, default_session_home, is_live, lookup_session_id,
    mount_overlay_record_read_only, resolve_session,
};
#[cfg(target_os = "linux")]
pub use runtime::{LEASE_FILENAME, StageLease};
pub use runtime::{checkpoint, session_execution};
pub use util::{startup_mark, startup_mark_session, write_private_json};
