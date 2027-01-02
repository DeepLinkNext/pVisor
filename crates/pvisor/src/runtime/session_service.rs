//! Durable Session operations shared by embedded and command-line frontends.
//!
//! Transport, terminal ownership and rendering belong to the caller. Context
//! checks run again under mutation leases; receipts remain scoped to operations.
use super::ExecutionRecord;
use crate::Session;
use pvisor_core::host_protocol::{SessionControlError, SessionControlErrorCode, SessionTarget};
use std::path::{Path, PathBuf};

mod apply_command;
mod branch;
pub use apply_command::{
    ApplyCommandExecution, ApplyCommandPicker, ApplyCommandRemaining, ApplyCommandRequest,
    ApplyCommandResponse, ApplyCommandScope, ApplyCommandSource, PROJECT_APPLY_SCOPE_KEY,
    ProjectApplyScope,
};
pub use branch::WorkspaceBranch;
mod capture;
mod configured;
pub use configured::{ConfiguredLaunch, StageLaunch};
mod effects;
mod filesystem;
pub use filesystem::{LaunchFilesystem, validate_prepared_workspace_request};
mod fork;
mod handoff;
pub use fork::{ExecutionForkRequest, ExecutionForkResponse};
pub use handoff::{ExportRequest, ExportResponse};
mod lifecycle;
pub mod paths;
pub mod policy;
#[cfg(test)]
mod tests;
pub(crate) mod versions;
mod views;
pub use capture::require_execution;
pub use capture::{CaptureRequest, CaptureResponse};
pub use versions::{WorkspaceScan, WorkspaceStorage};
#[cfg(all(feature = "lsm-stage", target_os = "linux", target_arch = "x86_64"))]
pub use versions::{WorkspaceVersion, WorkspaceVersions};

pub(crate) use lifecycle::preserve_apply_target;
pub use lifecycle::{RestoredExecution, ResumeRequest, ResumeResponse};
mod managed;
pub use managed::RunningSession;
mod restored;
pub(crate) mod stage;
mod workspace;
pub use effects::{DropRequest, MutationOutcome, MutationResponse};
pub use views::{
    ApplyBatch, ApplyHistory, ReviewContext, ReviewRequest, ReviewResponse, ReviewUnavailable,
};
pub(crate) mod status;
pub use status::{
    ApplySummary, DeniedSample, ExecutionSummary, FilesystemActivity, FilesystemSummary,
    LifecycleStatus, NetworkActivity, ObservationSource, StatusExecution, StatusOverlay,
    StatusRequest, StatusResponse, StatusTask,
};
pub use workspace::{
    WorkspaceCreateRequest, WorkspaceCreateResponse, WorkspaceDeleteRequest, WorkspaceGcRequest,
};

/// Request-local admission check for a selected Run record.
pub type RecordCheck<'a> = dyn Fn(&ExecutionRecord) -> anyhow::Result<()> + Send + Sync + 'a;

/// Request-local admission hooks, never process-global runtime state.
/// `check_record` applies the caller's admission fence in addition to
/// `expected_target`; cancellation hooks must not acquire Session leases.
#[derive(Default)]
pub struct ServiceContext<'a> {
    pub expected_target: Option<&'a SessionTarget>,
    pub check_cancelled: Option<&'a (dyn Fn() -> anyhow::Result<()> + Send + Sync)>,
    pub check_record: Option<&'a RecordCheck<'a>>,
}
#[derive(Clone, Copy)]
enum StageAccess {
    Observe,
    Mutate,
}

impl ServiceContext<'_> {
    fn lock_selected(
        &self,
        selected: &ExecutionRecord,
        access: StageAccess,
    ) -> anyhow::Result<(ExecutionRecord, super::StageLease)> {
        let (current, lease) = match access {
            StageAccess::Observe => selected.observe_current()?,
            StageAccess::Mutate => selected.lock_current()?,
        };
        check_selected_record(selected, &current)?;
        self.check(&current)?;
        Ok((current, lease))
    }

    fn lock_stopped(
        &self,
        selected: &ExecutionRecord,
        access: StageAccess,
    ) -> anyhow::Result<(ExecutionRecord, super::StageLease)> {
        let (current, lease) = self.lock_selected(selected, access)?;
        current.require_stopped()?;
        Ok((current, lease))
    }

    pub(super) fn lock_checkpoint(
        &self,
        selected: &ExecutionRecord,
    ) -> anyhow::Result<(ExecutionRecord, impl Send + use<>)> {
        let session = lock_selected_session(self, selected)?;
        let (current, stage) = self.lock_stopped(selected, StageAccess::Mutate)?;
        Ok((current, (stage, session)))
    }

    pub fn check(&self, record: &ExecutionRecord) -> anyhow::Result<()> {
        crate::docker::Store::check_bound_staged_record(record)?;
        if let Some(check) = self.check_cancelled {
            check()?;
        }
        if let Some(target) = self.expected_target {
            check_target(target, record)?;
        }
        if let Some(check) = self.check_record {
            check(record)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct SessionSelection {
    pub selector: Option<PathBuf>,
    pub storage: PathBuf,
}

/// Stateless facade. No CLI argument, output or transport dependencies.
pub struct SessionService;
impl SessionService {
    // The CLI has already resolved a selector and pinned the target. For a
    // direct stage, only recheck routing here; never give an admission hook
    // a partial projection in place of the usual fully resolved record.
    fn resolve_query(
        context: &ServiceContext<'_>,
        selection: &SessionSelection,
    ) -> anyhow::Result<ExecutionRecord> {
        if context.expected_target.is_some()
            && context.check_record.is_none()
            && let Some(stage) = selection.selector.as_deref()
            && stage.is_absolute()
            && stage
                .join(super::registry::EXECUTION_RECORD_FILENAME)
                .is_file()
        {
            let record = ExecutionRecord::read_query_target(stage)?;
            context.check(&record)?;
            return Ok(record);
        }
        Self::resolve(context, selection)
    }

    pub fn resolve(
        context: &ServiceContext<'_>,
        selection: &SessionSelection,
    ) -> anyhow::Result<ExecutionRecord> {
        let record = super::resolve_session(selection.selector.as_deref(), &selection.storage)?;
        context.check(&record)?;
        Ok(record)
    }
}

pub fn check_target(target: &SessionTarget, record: &ExecutionRecord) -> anyhow::Result<()> {
    target.validate()?;
    let generation = record.overlay.as_ref().map(|o| o.generation.to_string());
    if target.session_id != record.session_id
        || target.execution_id != record.execution_id
        || target.generation != generation
    {
        return Err(SessionControlError::new(
            SessionControlErrorCode::Conflict,
            "stale Session, Execution, or workspace generation",
        )
        .into());
    }
    Ok(())
}
impl From<&ExecutionRecord> for SessionTarget {
    fn from(record: &ExecutionRecord) -> Self {
        Self {
            session_id: record.session_id.clone(),
            execution_id: record.execution_id.clone(),
            generation: record.overlay.as_ref().map(|o| o.generation.to_string()),
        }
    }
}

pub fn check_selected_record(
    selected: &ExecutionRecord,
    current: &ExecutionRecord,
) -> anyhow::Result<()> {
    check_target(&selected.into(), current)
}
pub fn validate_request_id(id: &str) -> anyhow::Result<()> {
    pvisor_core::host_protocol::SessionControlRequest {
        version: pvisor_core::host_protocol::SESSION_CONTROL_VERSION,
        request_id: id.to_owned(),
        target: None,
        command: (),
    }
    .validate()?;
    if id.trim().is_empty() {
        return Err(SessionControlError::new(
            SessionControlErrorCode::InvalidRequest,
            "durable request id must not be blank",
        )
        .into());
    }
    Ok(())
}
pub fn lock_selected_session(
    context: &ServiceContext<'_>,
    record: &ExecutionRecord,
) -> anyhow::Result<Option<(Session, impl Send + use<>)>> {
    lock_selected_session_mode(context, record, StageAccess::Mutate)
}

// Preserve mutation lock order: Session directory -> ExecutionSession -> Execution lease.
// Observation takes the identical exclusive flock, but never initializes its file.
fn lock_selected_session_mode(
    context: &ServiceContext<'_>,
    record: &ExecutionRecord,
    access: StageAccess,
) -> anyhow::Result<Option<(Session, super::registry::StageLease)>> {
    let Some((current, lease)) = lock_session_metadata(record, access)? else {
        return Ok(None);
    };
    let current_record = ExecutionRecord::read(current.active_stage())?;
    check_selected_record(record, &current_record)?;
    context.check(&current_record)?;
    Ok(Some((current, lease)))
}

// The caller must still check the current Execution and its generation.
fn lock_session_metadata(
    record: &ExecutionRecord,
    access: StageAccess,
) -> anyhow::Result<Option<(Session, super::registry::StageLease)>> {
    let Some(template) = Session::read(record)? else {
        return Ok(None);
    };
    let lease = match access {
        StageAccess::Observe => {
            super::StageLease::observe_existing(&template.root().join("execution-operation"))?
        }
        StageAccess::Mutate => template.lock()?,
    };
    let current = template.current()?;
    current.validate_record_target(record)?;
    Ok(Some((current, lease)))
}

pub fn execution_blocker(record: &ExecutionRecord) -> Option<String> {
    match Session::read(record) {
        Ok(session) => execution_blocker_for_session(record, session.as_ref()),
        Err(error) => Some(format!("{error:#}")),
    }
}

fn execution_blocker_for_session(
    record: &ExecutionRecord,
    session: Option<&Session>,
) -> Option<String> {
    if let Err(error) = super::owned_workspace::reject_stage_reconstruction(&record.stage_dir()) {
        return Some(format!("{error:#}"));
    }
    let Some(session) = session else {
        return Some("CAPABILITY_UNSUPPORTED: this Session has no native execution handoff".into());
    };
    if let Err(error) = super::session_execution::require_native_handoff(record, session) {
        return Some(format!("{error:#}"));
    }
    if session.config().vm.prepared_rootfs.is_some() {
        return Some(
            "native execution capture/restore is unsupported for prepared rootfs sources".into(),
        );
    }
    if !cfg!(any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64")
    )) {
        return Some("native execution checkpoints are unsupported on this platform".into());
    }
    if session.config().overlaynet.mode != crate::OverlayNetMode::Off {
        return Some("native execution checkpoints require --overlaynet off; the Session's networking is retained".into());
    }
    if session.config().vm.rootfs.as_deref() == Some(Path::new("/")) {
        return Some(
            "native execution checkpoints require an owned rootfs; host root is unsupported".into(),
        );
    }
    if session.config().vm.cold_pager_requested()
        || session.config().vm.ram_backing.is_some()
        || session.config().vm.ram_compression
    {
        return Some("native restore requires private RAM without live writable backing, a memory pool or cold pager".into());
    }
    None
}
