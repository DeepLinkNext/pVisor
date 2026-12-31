//! Stopped execution evidence shared by CLI and runtime integration tests.
use pvisor::{ExecutionBundle, ExecutionRecord, ExecutionRecordState};
use pvisor_core::{ExecutionResult, ExecutionState, OverlayRecord, OverlayState, OverlayUpper};
use std::path::Path;

pub fn record(
    stage: &Path,
    session: &str,
    execution: &str,
    target: Option<&Path>,
) -> ExecutionRecord {
    ExecutionRecord {
        schema_version: 3,
        completion_protocol: 2,
        session_id: session.into(),
        owner_session_id: session.into(),
        execution_id: Some(execution.into()),
        agent: "test".into(),
        command: vec!["/bin/true".into()],
        pid: 0,
        state: ExecutionRecordState::Completed,
        started_at_unix_ms: 10,
        finished_at_unix_ms: Some(20),
        storage: stage.into(),
        workspace: target.map(Path::to_owned),
        overlay: target.map(|target| overlay(stage, session, target, 7)),
        parent_session_id: None,
        task_id: None,
        live_control: None,
        executor: None,
        executor_plan: None,
        project_apply_scope: None,
        overlaynet_listen: None,
        network_interception: None,
        network_interception_metrics: None,
        filesystem_observation: None,
        gateway_listen: None,
        network: serde_json::to_value(pvisor_core::NetworkCapability::Ambient).unwrap(),
        network_policy: None,
        environment: Default::default(),
        resource_limits: Default::default(),
        overlay_lowers: vec![],
        lineage: None,
        orchestration: Default::default(),
        operation: None,
    }
}

pub fn overlay(stage: &Path, session: &str, target: &Path, generation: u64) -> OverlayRecord {
    OverlayRecord {
        id: session.into(),
        generation,
        target: target.into(),
        upper: OverlayUpper {
            upper_dir: stage.join("upper"),
            work_dir: stage.join("work"),
        },
        merged_dir: stage.join("merged"),
        stage_dir: stage.into(),
        state: OverlayState::Staged,
        auto_apply: false,
        auto_discard: false,
        protect_target: false,
        baseline_lower: None,
        excluded_paths: vec![],
        access_policy: Default::default(),
    }
}

pub fn result(record: &ExecutionRecord) -> ExecutionResult {
    let (state, exit_code) = match record.state {
        ExecutionRecordState::Completed => (ExecutionState::Completed, Some(0)),
        ExecutionRecordState::Failed => (ExecutionState::Failed, Some(1)),
        ExecutionRecordState::Cancelled => (ExecutionState::Cancelled, None),
        other => panic!("expected a terminal task fixture, got {other:?}"),
    };
    ExecutionResult {
        session_id: record.session_id.clone().into(),
        execution_id: record.execution_id.clone().unwrap().into(),
        state,
        started_at_unix_ms: record.started_at_unix_ms,
        finished_at_unix_ms: record.finished_at_unix_ms.unwrap(),
        exit_code,
        failure: None,
        completion_error: None,
        output: Default::default(),
        value: None,
        metrics: Default::default(),
        artifacts: vec![],
        warnings: vec![],
        executor_observations: Default::default(),
    }
}

#[derive(serde::Serialize)]
struct Receipt {
    version: u16,
    result: ExecutionResult,
    bundle_blake3: String,
}

pub fn publish(record: &ExecutionRecord, bundle: Option<ExecutionBundle>) {
    record.write().unwrap();
    let stage = record.stage_dir();
    let mut result = result(record);
    let bundle =
        bundle.unwrap_or_else(|| ExecutionBundle::capture(record, &result, false).unwrap());
    let path = bundle.write(&stage).unwrap();
    result.state = bundle.execution.state;
    result.exit_code = bundle.execution.exit_code;
    result.executor_observations = bundle.executor_observations;
    let receipt = Receipt {
        version: record.completion_protocol,
        result,
        bundle_blake3: blake3::hash(&std::fs::read(path).unwrap())
            .to_hex()
            .to_string(),
    };
    pvisor::write_private_json(&stage.join("completion.json"), &receipt).unwrap();
}
