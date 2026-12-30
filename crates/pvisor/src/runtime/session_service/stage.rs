//! Independently leased file effects of one Session execution. The Run and
//! Bundle on disk are compatibility projections for existing review clients.
use super::{ProjectApplyScope, check_selected_record};
use crate::runtime::{self, RunRecord, RunRecordState, SessionDirectoryLock, StagedRunLease};
use anyhow::{Context, ensure};
use pvisor_core::overlay::{OverlayState, StageDurability, StageRecording};
use std::path::PathBuf;

pub(crate) struct Stage {
    pub(crate) record: RunRecord,
    _directory: SessionDirectoryLock,
    _lease: StagedRunLease,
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
        let lease = StagedRunLease::acquire_new(&directory)?;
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
        let record = RunRecord {
            schema_version: 3,
            completion_protocol: Some(runtime::completion::VERSION),
            run_id: id,
            session_id: owner.session.into(),
            execution_id: Some(owner.execution.into()),
            command: owner.command.to_vec(),
            started_at_unix_ms: owner.started_ms,
            state: RunRecordState::Running,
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
            parent_run_id: None,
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
        record: RunRecord,
        directory: SessionDirectoryLock,
        lease: StagedRunLease,
    ) -> Self {
        Self {
            record,
            _directory: directory,
            _lease: lease,
        }
    }

    pub(crate) fn observe(selected: &RunRecord) -> anyhow::Result<Self> {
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
    record: &mut RunRecord,
    code: i32,
    finished_ms: u64,
) -> anyhow::Result<()> {
    let execution = record
        .execution_id
        .as_ref()
        .context("missing stage execution")?;
    let result: pvisor_core::RunResult = serde_json::from_value(serde_json::json!({
        "run_id":record.run_id, "execution_id":execution, "state":if code == 0 {"completed"} else {"failed"},
        "started_at_unix_ms":record.started_at_unix_ms, "finished_at_unix_ms":finished_ms, "exit_code":code,
        "warnings":["Container owner observed VMM exit and sealed this bind stage; no executor isolation attestation is claimed."]
    }))?;
    let snapshot = crate::AgentCtlSnapshot {
        run_id: record.run_id.clone(),
        execution_id: execution.clone(),
        directive: pvisor_core::protocol::AgentDirective::Continue,
        clients: vec![],
    };
    crate::RunBundle::capture(record, &result, snapshot, false)?.write(&record.stage_dir())?;
    runtime::completion::Completion::commit(record, &result)?;
    runtime::completion::Completion::observe_record(record)?
        .context("completion receipt missing")?;
    record.write()
}
