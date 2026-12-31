//! Independently leased file effects of one Session execution. The Run and
//! Bundle on disk are compatibility projections for existing review clients.
use super::{ProjectApplyScope, check_selected_record};
use crate::runtime::{
    self, ExecutionRecord, ExecutionRecordState, SessionDirectoryLock, StageLease,
};
use anyhow::{Context, ensure};
use pvisor_core::overlay::{OverlayState, StageDurability, StageRecording};
use std::path::PathBuf;

pub(crate) struct Stage {
    pub(crate) record: ExecutionRecord,
    _directory: SessionDirectoryLock,
    _lease: StageLease,
}

pub(crate) struct StageOwner<'a> {
    pub session: &'a str,
    pub execution: &'a str,
    pub command: &'a [String],
    pub started_ms: u64,
}

impl Stage {
    pub(crate) fn create(
        owner: &StageOwner<'_>,
        directory: PathBuf,
        target: PathBuf,
        binding: (&str, serde_json::Value),
    ) -> anyhow::Result<Self> {
        ensure!(
            !owner.session.is_empty() && !owner.execution.is_empty(),
            "missing stage owner"
        );
        let lease = StageLease::acquire_new(&directory)?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let scope = ProjectApplyScope::capture(&target)?;
        let lowers = vec![target.clone()];
        let overlay = runtime::prepare_overlay_record_mountless(
            &runtime::new_stage_record(&id, target.clone(), directory.clone()),
            &lowers,
            Default::default(),
            &id,
            runtime::StageStart::Fresh,
            StageDurability::Checkpoint,
            StageRecording::On,
        )?;
        runtime::save_lower_mutability(
            &directory,
            &lowers,
            &[pvisor_overlay_core::LayerMutability::Mutable],
        )?;
        let record = ExecutionRecord {
            schema_version: runtime::registry::EXECUTION_RECORD_SCHEMA_VERSION,
            completion_protocol: runtime::completion::VERSION,
            session_id: id,
            owner_session_id: owner.session.into(),
            execution_id: Some(owner.execution.into()),
            command: owner.command.to_vec(),
            started_at_unix_ms: owner.started_ms,
            state: ExecutionRecordState::Running,
            pid: std::process::id(),
            agent: "docker-staged-bind-owner".into(),
            storage: directory,
            workspace: Some(target),
            project_apply_scope: Some(scope),
            overlay: Some(overlay),
            overlay_lowers: lowers,
            orchestration: [(binding.0.to_owned(), binding.1)].into(),
            network: serde_json::json!({}),
            network_policy: None,
            network_interception: None,
            network_interception_metrics: None,
            filesystem_observation: None,
            environment: Default::default(),
            resource_limits: Default::default(),
            executor: None,
            executor_plan: None,
            operation: None,
            lineage: None,
            parent_session_id: None,
            task_id: None,
            finished_at_unix_ms: None,
            live_control: None,
            gateway_listen: None,
            overlaynet_listen: None,
        };
        record.write()?;
        record.initialize_apply_observation_locks()?;
        let directory = SessionDirectoryLock::acquire(&record, "docker-generation-owner")?;
        Ok(Self::leased(record, directory, lease))
    }

    pub(crate) fn leased(
        record: ExecutionRecord,
        directory: SessionDirectoryLock,
        lease: StageLease,
    ) -> Self {
        Self {
            record,
            _directory: directory,
            _lease: lease,
        }
    }

    pub(crate) fn observe(selected: &ExecutionRecord) -> anyhow::Result<Self> {
        let directory = SessionDirectoryLock::observe_existing(selected)?;
        let (record, lease) = selected.observe_current()?;
        check_selected_record(selected, &record)?;
        record.require_stopped()?;
        Ok(Self::leased(record, directory, lease))
    }

    pub(crate) fn seal(&mut self, code: i32, finished_ms: u64) -> anyhow::Result<()> {
        let record = &mut self.record;
        let overlay = record.overlay.as_mut().context("missing stage overlay")?;
        ensure!(
            overlay.state == OverlayState::Active,
            "stage already sealed"
        );
        runtime::stage_overlay_record(overlay)?;
        publish_review_evidence(record, code, finished_ms)
    }
}

// The existing receipt format binds a reviewable inventory to its owner and
// project scope. It is not a second process, agent or isolation attestation.
fn publish_review_evidence(
    record: &mut ExecutionRecord,
    code: i32,
    finished_ms: u64,
) -> anyhow::Result<()> {
    let execution = record
        .execution_id
        .as_ref()
        .context("missing stage execution")?;
    let result = pvisor_core::ExecutionResult {
        session_id: record.session_id.clone().into(),
        execution_id: execution.clone().into(),
        state: if code == 0 {
            pvisor_core::ExecutionState::Completed
        } else {
            pvisor_core::ExecutionState::Failed
        },
        started_at_unix_ms: record.started_at_unix_ms,
        finished_at_unix_ms: finished_ms,
        exit_code: Some(code),
        failure: None,
        completion_error: None,
        value: None,
        output: Default::default(),
        metrics: Default::default(),
        artifacts: Vec::new(),
        executor_observations: Default::default(),
        warnings: vec!["Container owner observed VMM exit and sealed this bind stage; no executor isolation attestation is claimed.".into()],
    };
    crate::ExecutionBundle::capture(record, &result, false)?.write(&record.stage_dir())?;
    runtime::completion::Completion::commit(record, &result)?;
    runtime::completion::Completion::observe_record(record)?
        .committed
        .context("completion receipt missing")?;
    record.write()
}
