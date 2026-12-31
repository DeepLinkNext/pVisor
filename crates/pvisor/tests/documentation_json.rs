//! Real, normalized documentation samples remain readable by the product reader.
#[path = "../../../tests/execution_fixture.rs"]
mod execution_fixture;
use pvisor::{EXECUTION_BUNDLE_FILENAME, ExecutionBundle};
use serde_json::Value;

fn sample() -> ExecutionBundle {
    serde_json::from_str(include_str!("fixtures/bundles/v6-review.json")).unwrap()
}

fn published(bundle: ExecutionBundle) -> anyhow::Result<tempfile::TempDir> {
    let directory = tempfile::tempdir()?;
    let execution = &bundle.execution;
    let mut record = execution_fixture::record(
        directory.path(),
        &execution.session_id,
        &execution.execution_id,
        None,
    );
    record
        .owner_session_id
        .clone_from(&execution.owner_session_id);
    record.command.clone_from(&execution.command);
    record.agent.clone_from(&execution.agent);
    record.executor.clone_from(&execution.executor);
    record.started_at_unix_ms = execution.started_at_unix_ms;
    record.finished_at_unix_ms = Some(execution.finished_at_unix_ms);
    execution_fixture::publish(&record, Some(bundle));
    Ok(directory)
}

fn read(bundle: ExecutionBundle) -> anyhow::Result<ExecutionBundle> {
    let directory = published(bundle)?;
    ExecutionBundle::read(directory.path())
}

fn read_invalid(value: &Value) -> anyhow::Result<ExecutionBundle> {
    // Keep the record and receipt valid so the reader reaches Bundle validation.
    let directory = published(sample())?;
    std::fs::write(
        directory.path().join(EXECUTION_BUNDLE_FILENAME),
        serde_json::to_vec(value)?,
    )?;
    ExecutionBundle::read(directory.path())
}

#[test]
fn real_review_sample_is_readable_and_distinguishes_deletion_from_success() {
    let bundle = read(sample()).expect("documented schema-6 review output");
    assert_eq!(bundle.execution.exit_code, Some(0));
    assert!(bundle.safety.filesystem_read_non_bypassable);
    assert!(bundle.safety.filesystem_write_non_bypassable);
    assert!(bundle.safety.network_non_bypassable);
    let changes = &bundle.filesystem.unwrap().changes;
    assert!(
        changes
            .iter()
            .any(|entry| entry.path == "obsolete.txt" && entry.kind == pvisor::ChangeKind::Deleted)
    );
    assert!(
        changes
            .iter()
            .any(|entry| entry.path == "src/result.txt" && entry.kind == pvisor::ChangeKind::Added)
    );
}

#[test]
fn bundle_timing_roundtrips_without_cross_clock_constraints() {
    for (started, finished, duration) in [(0_u64, 0_u64, 37_u64), (10, 20, 11), (20, 10, 7)] {
        let mut bundle = sample();
        bundle.execution.started_at_unix_ms = started;
        bundle.execution.finished_at_unix_ms = finished;
        bundle.execution.duration_ms = duration;
        let restored = read(bundle).expect("wall-clock samples do not constrain elapsed duration");
        assert_eq!(restored.execution.started_at_unix_ms, started);
        assert_eq!(restored.execution.finished_at_unix_ms, finished);
        assert_eq!(restored.execution.duration_ms, duration);
    }
    for field in ["started_at_unix_ms", "finished_at_unix_ms", "duration_ms"] {
        let mut value = serde_json::to_value(sample()).unwrap();
        value["run"][field] = Value::from(-1);
        let error = read_invalid(&value).unwrap_err();
        assert!(
            error.is::<serde_json::Error>(),
            "negative {field}: {error:#}"
        );
    }
}

#[test]
fn documented_reader_requires_a_completion_receipt() {
    let directory = published(sample()).unwrap();
    std::fs::remove_file(directory.path().join("completion.json")).unwrap();
    let error = ExecutionBundle::read(directory.path()).unwrap_err();
    assert!(error.to_string().contains("EXECUTION_UNKNOWN"), "{error:#}");
}

#[test]
fn documented_reader_rejects_unknown_versions_and_missing_observations() {
    let mut value = serde_json::to_value(sample()).unwrap();
    value["schema_version"] = Value::from(99);
    assert!(
        read_invalid(&value)
            .unwrap_err()
            .to_string()
            .contains("unsupported execution Bundle schema")
    );
    let mut value = serde_json::to_value(sample()).unwrap();
    value
        .as_object_mut()
        .unwrap()
        .remove("executor_observations");
    assert!(
        read_invalid(&value)
            .unwrap_err()
            .to_string()
            .contains("executor_observations")
    );
}

#[test]
fn documented_omission_is_different_from_an_observed_zero() {
    let mut bundle = sample();
    assert_eq!(bundle.network.intercepted.take().unwrap().requests_seen, 0);
    assert_eq!(bundle.execution.exit_code, Some(0));
    assert!(read(bundle).unwrap().network.intercepted.is_none());
    let status: Value =
        serde_json::from_str(include_str!("fixtures/bundles/legacy-status.json")).unwrap();
    assert!(status.get("schema_version").is_none());
    assert_eq!(status["observations"]["network"]["requests_seen"], 0);
    let checkpoint: Value = serde_json::from_str(include_str!(
        "../../../docs/overrides/assets/examples/json/checkpoint-list.json"
    ))
    .unwrap();
    assert_eq!(checkpoint["schema_version"], 1);
    assert_eq!(checkpoint["operation"], "checkpoint.list");
    assert_eq!(checkpoint["checkpoints"], serde_json::json!([]));
}
