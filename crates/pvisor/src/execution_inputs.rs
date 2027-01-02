//! Runtime-owned guest overlay geometry.
#![deny(missing_docs)]
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Private generation boot receipt, independent of the writable stage directory.
#[derive(Serialize, Deserialize)]
pub(crate) enum ImageStorage {
    Native,
    NativeReason(String),
    #[cfg(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64"))]
    WorkspaceWal(crate::StageRevision),
}

/// Runtime-prepared overlay geometry for a guest filesystem adapter.
/// Borrowed from ExecutionContext; these paths do not grant ownership past the
/// executor's `execute` future. The executor must stop all writers before returning.
/// Runtime teardown retains responsibility for sealing, review/apply and cleanup.
/// Inode/handle tables and protocol state remain owned by the executor's adapter.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuestOverlay {
    pub(crate) lowers: Vec<PathBuf>,
    #[serde(default)]
    pub(crate) lower_mutability: Vec<pvisor_core::overlay::LayerMutability>,
    #[serde(default)]
    pub(crate) apply_target: Option<PathBuf>,
    #[serde(default)]
    pub(crate) baseline_lower: Option<PathBuf>,
    pub(crate) upper: PathBuf,
    pub(crate) work: Option<PathBuf>,
    #[serde(default)]
    pub(crate) preimages: Option<PathBuf>,
    #[serde(default)]
    pub(crate) excluded: Vec<PathBuf>,
    #[serde(default)]
    pub(crate) access_policy: pvisor_core::overlay::FileAccessPolicy,
}
impl GuestOverlay {
    pub(crate) fn from_stage(
        record: &pvisor_core::overlay::OverlayRecord,
        lowers: Vec<PathBuf>,
        lower_mutability: Vec<pvisor_core::overlay::LayerMutability>,
    ) -> Self {
        Self {
            lowers,
            lower_mutability,
            apply_target: Some(record.target.clone()),
            baseline_lower: record.baseline_lower.clone(),
            upper: record.upper.upper_dir.clone(),
            work: Some(record.upper.work_dir.clone()),
            preimages: Some(record.stage_dir.join("preimages")),
            excluded: record.excluded_paths.clone(),
            access_policy: record.access_policy.clone(),
        }
    }

    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    pub(crate) fn vm_config(
        &self,
        baseline_content_index: Option<pvisor_vm::api::BaselineContentIndex>,
    ) -> pvisor_vm::api::OverlayConfig {
        use pvisor_vm::api::{OverlayConfig, PermissionSemantics};
        OverlayConfig {
            lower_dirs: self.lowers.clone(),
            lower_mutability: if self.lower_mutability.is_empty() {
                vec![pvisor_overlay_core::LayerMutability::Mutable; self.lowers.len()]
            } else {
                self.lower_mutability.clone()
            },
            upper_dir: self.upper.clone(),
            work_dir: self.work.clone(),
            preimage_dir: self.preimages.clone(),
            apply_target: self.apply_target.clone(),
            baseline_lower: self.baseline_lower.clone(),
            baseline_content_index,
            excluded_paths: self.excluded.clone(),
            access_policy: self.access_policy.clone(),
            semantics: PermissionSemantics::LinuxComplete,
        }
    }

    /// Ordered lower layers. Mutability declarations have matching order.
    pub fn lowers(&self) -> &[PathBuf] {
        &self.lowers
    }
    /// Declared stability for each lower, not a physical snapshot guarantee.
    pub fn lower_mutability(&self) -> &[pvisor_core::overlay::LayerMutability] {
        &self.lower_mutability
    }
    /// Writable upper owned by the current Execution.
    pub fn upper(&self) -> &Path {
        &self.upper
    }
    /// Optional adapter work directory, owned by the current Execution.
    pub fn work(&self) -> Option<&Path> {
        self.work.as_deref()
    }
    /// Original review/apply destination, not a writable guest share.
    pub fn apply_target(&self) -> Option<&Path> {
        self.apply_target.as_deref()
    }
    /// Optional separate read baseline for conflict detection.
    pub fn baseline_lower(&self) -> Option<&Path> {
        self.baseline_lower.as_deref()
    }
    /// Preimage/observation journal path for the shared filesystem service.
    pub fn preimages(&self) -> Option<&Path> {
        self.preimages.as_deref()
    }
    /// Relative paths hidden from this guest view.
    pub fn excluded(&self) -> &[PathBuf] {
        &self.excluded
    }
    /// Effective policy to install in the guest filesystem service.
    pub fn access_policy(&self) -> &pvisor_core::overlay::FileAccessPolicy {
        &self.access_policy
    }
}
