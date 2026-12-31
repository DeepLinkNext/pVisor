//! Execution completion commits the Bundle before terminal status publication.
//! The receipt binds the result to immutable Bundle bytes; Run/Session state is a projection.

use super::ExecutionRecord;
#[cfg(test)]
use super::ExecutionRecordState;
use anyhow::{Context, ensure};
use pvisor_core::{ExecutionResult, ExecutionState};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub(crate) const VERSION: u16 = 2;
const FILENAME: &str = "completion.json";
const MAX_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Completion {
    version: u16,
    pub(crate) result: ExecutionResult,
    bundle_blake3: String,
}

/// Evidence for one record read. Never carry it across a lease acquisition.
pub(super) struct Observation {
    pub committed: Option<(Completion, super::bundle::ExecutionBundle)>,
    projection_changed: bool,
}

#[derive(Debug, thiserror::Error)]
#[error("completion data exceeds size limit ({MAX_BYTES} bytes)")]
pub(super) struct SizeLimit;

fn check_size(bytes: u64) -> anyhow::Result<()> {
    ensure!(bytes <= MAX_BYTES, SizeLimit);
    Ok(())
}

pub(super) fn write_file(
    path: &Path,
    value: &impl Serialize,
    session_id: &str,
    object: &str,
) -> anyhow::Result<()> {
    let bytes = crate::util::persistence_step(session_id, object, "serialize", || {
        serde_json::to_vec_pretty(value)
    })?;
    check_size(bytes.len() as u64).context(crate::util::PublicationError { published: false })?;
    crate::util::write_session_bytes(path, &bytes, session_id, object)
}

pub(crate) fn read_file(path: &Path) -> anyhow::Result<Vec<u8>> {
    let mut profile = crate::startup_profile::Span::start("completion.read_file");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "completion data must be a regular file");
    check_size(metadata.len())?;
    // Length is an allocation hint; the bounded read still catches later growth.
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    check_size(bytes.len() as u64)?;
    profile.success(Some(bytes.len() as u64));
    Ok(bytes)
}

impl Completion {
    pub(crate) fn commit(record: &ExecutionRecord, result: &ExecutionResult) -> anyhow::Result<()> {
        use pvisor_core::persistence::Persistence;
        Self::commit_using(record, result, Persistence::sync_directory)
    }

    fn commit_using(
        record: &ExecutionRecord,
        result: &ExecutionResult,
        sync: impl FnOnce(&Path) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        if let Some(committed) = Self::load(record)? {
            ensure!(
                serde_json::to_value(&committed.result)? == serde_json::to_value(result)?,
                "Execution completion is already committed with a different result"
            );
            // A previous acknowledgement may have been lost after rename.
            // Reading matching bytes proves visibility, not the parent barrier.
            return sync(&record.stage_dir());
        }
        let stage = record.stage_dir();
        let bundle_bytes = read_file(&super::bundle::ExecutionBundle::path(&stage))?;
        let receipt = Self {
            version: VERSION,
            result: result.clone(),
            bundle_blake3: blake3::hash(&bundle_bytes).to_hex().to_string(),
        };
        receipt.validate(record)?;
        let bundle: super::bundle::ExecutionBundle = serde_json::from_slice(&bundle_bytes)?;
        bundle.validate()?;
        receipt.check_result(&bundle)?;
        write_file(
            &stage.join(FILENAME),
            &receipt,
            &record.session_id,
            "completion_receipt",
        )
    }

    pub(crate) fn load(record: &ExecutionRecord) -> anyhow::Result<Option<Self>> {
        Ok(Self::load_with_bundle(record, None)?.map(|(receipt, _)| receipt))
    }

    /// When returning a Bundle to a caller, verify those exact bytes rather
    /// than reopening a potentially replaced file.
    pub(super) fn load_with_bundle(
        record: &ExecutionRecord,
        bytes_to_verify: Option<&[u8]>,
    ) -> anyhow::Result<Option<(Self, super::bundle::ExecutionBundle)>> {
        record.validate_schema()?;
        let mut profile = crate::startup_profile::Span::start("completion.load");
        let bytes = match read_file(&record.stage_dir().join(FILENAME)) {
            Ok(bytes) => bytes,
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
            {
                profile.success(None);
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let receipt: Self = serde_json::from_slice(&bytes)?;
        receipt.validate(record)?;
        let stored;
        let bundle = match bytes_to_verify {
            Some(bytes) => bytes,
            None => {
                stored = read_file(&super::bundle::ExecutionBundle::path(&record.stage_dir()))?;
                &stored
            }
        };
        let mut validation = crate::startup_profile::Span::start("completion.validate_bundle");
        let decoded: super::bundle::ExecutionBundle = serde_json::from_slice(bundle)?;
        decoded.validate()?;
        let bundle_hash = blake3::hash(bundle);
        ensure!(
            bundle_hash.to_hex().as_str() == receipt.bundle_blake3,
            "completion Bundle digest mismatch"
        );
        receipt.check_result(&decoded)?;
        ensure!(
            record.project_apply_scope == decoded.project_apply_scope,
            "project apply scope contradicts completion Bundle"
        );
        validation.success(None);
        profile.success(None);
        Ok(Some((receipt, decoded)))
    }

    fn check_result(&self, bundle: &super::bundle::ExecutionBundle) -> anyhow::Result<()> {
        ensure!(
            bundle.execution.session_id == self.result.session_id.as_str()
                && bundle.execution.execution_id == self.result.execution_id.as_str()
                && bundle.execution.state == self.result.state
                && bundle.execution.exit_code == self.result.exit_code
                && bundle.execution.started_at_unix_ms == self.result.started_at_unix_ms
                && bundle.execution.finished_at_unix_ms == self.result.finished_at_unix_ms,
            "completion result contradicts Bundle"
        );
        Ok(())
    }

    fn validate(&self, record: &ExecutionRecord) -> anyhow::Result<()> {
        ensure!(
            self.result.completion_error.is_none(),
            "completion receipt cannot contain a return-time persistence error"
        );
        ensure!(
            self.version == VERSION && record.completion_protocol == VERSION,
            "unsupported completion protocol"
        );
        ensure!(
            self.result.session_id.as_str() == record.session_id
                && Some(self.result.execution_id.as_str()) == record.execution_id.as_deref(),
            "completion Execution identity mismatch"
        );
        super::execution::record_state(self.result.state)?;
        if self.result.state == ExecutionState::Hibernated {
            pvisor_core::operation::ExecutionSuspension::from_result(&self.result)?;
        }
        Ok(())
    }

    pub(super) fn observe_record(record: &mut ExecutionRecord) -> anyhow::Result<Observation> {
        let committed = Self::load_with_bundle(record, None)?;
        let previous = (record.state, record.finished_at_unix_ms);
        let had_endpoint = record.live_control.is_some();
        super::execution::project_record(
            record,
            committed.as_ref().map(|(receipt, _)| &receipt.result),
        )?;
        Ok(Observation {
            committed,
            projection_changed: had_endpoint
                || previous != (record.state, record.finished_at_unix_ms),
        })
    }
}

/// Called only under both the Session metadata lock (if present) and Execution lease.
#[cfg(test)]
pub(crate) fn reconcile(record: &mut ExecutionRecord) -> anyhow::Result<()> {
    let mut session = crate::Session::read(record)?;
    let observation = Completion::observe_record(record)?;
    reconcile_session(record, session.as_mut(), observation)
}

/// Reuse a Session freshly read under its metadata lease. The caller also owns
/// the Execution lease; neither selection-time snapshots nor cached file
/// authority may be passed here.
pub(super) fn reconcile_session(
    record: &ExecutionRecord,
    session: Option<&mut crate::Session>,
    observation: Observation,
) -> anyhow::Result<()> {
    let completion = observation.committed.map(|(receipt, _)| receipt);
    if completion.is_some() {
        use pvisor_core::persistence::Persistence;
        Persistence::sync_directory(&record.stage_dir())
            .context("confirm completion directory durability before reconciliation")?;
    }
    if let Some(session) = session {
        let changed = session.apply(super::execution::SessionTransition::CompletionObserved {
            record,
            result: completion.as_ref().map(|receipt| &receipt.result),
        })?;
        if changed {
            session.write()?;
        }
    }
    // An absent receipt makes the query Unknown, not a replacement terminal
    // record. The completion owner may still publish its original result.
    if completion.is_some() && observation.projection_changed {
        record.write()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExecutionBundle;
    use rstest::rstest;

    #[test]
    #[ignore = "subprocess probe for completion_persistence_logging_is_opt_in"]
    fn completion_persistence_diagnostic_child() {
        let root = tempfile::tempdir().unwrap();
        let (record, result) = fixture(root.path());
        Completion::commit(&record, &result).unwrap();
        assert_eq!(
            Completion::load(&record).unwrap().unwrap().result.exit_code,
            Some(0)
        );
    }

    #[rstest]
    #[case::default(None)]
    #[case::disabled(Some("0"))]
    #[case::enabled(Some("1"))]
    fn completion_persistence_logging_is_opt_in(#[case] setting: Option<&str>) {
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};
        let root = tempfile::tempdir().unwrap();
        let stderr_path = root.path().join("stderr");
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "runtime::completion::tests::completion_persistence_diagnostic_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root.path())
            .env("TMPDIR", root.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&stderr_path).unwrap());
        if let Some(value) = std::env::var_os("LD_LIBRARY_PATH") {
            command.env("LD_LIBRARY_PATH", value);
        }
        if let Some(value) = setting {
            command.env("PVISOR_STARTUP_TIMING", value);
        }
        let mut child = command.spawn().unwrap();
        let pid = child.id();
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("completion diagnostic child timed out");
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(std::fs::metadata(&stderr_path).unwrap().len() < 32 * 1024);
        let stderr = std::fs::read_to_string(&stderr_path).unwrap();
        assert!(status.success(), "{stderr}");
        if setting != Some("1") {
            assert!(stderr.is_empty(), "{stderr}");
            return;
        }
        let records: Vec<_> = stderr
            .lines()
            .filter(|line| line.contains("object=completion_receipt "))
            .collect();
        let phases: Vec<_> = records
            .iter()
            .map(|line| {
                assert!(line.starts_with("pvisor-persistence "));
                assert!(line.contains(&format!("pid={pid} ")));
                assert!(line.contains("run_id=\"run-completion\" "));
                assert!(line.contains("outcome=ok"));
                let tid = line
                    .split_whitespace()
                    .find_map(|field| field.strip_prefix("tid="))
                    .unwrap()
                    .parse::<u64>()
                    .unwrap();
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                assert_ne!(tid, 0);
                #[cfg(not(any(target_os = "linux", target_os = "macos")))]
                assert_eq!(tid, 0);
                assert!(!line.contains(root.path().to_str().unwrap()));
                line.split_whitespace()
                    .find_map(|field| field.strip_prefix("phase="))
                    .unwrap()
            })
            .collect();
        assert_eq!(
            phases,
            [
                "serialize",
                "directory_prepare",
                "directory_prepare_sync",
                "file_write",
                "file_sync",
                "rename",
                "directory_sync",
            ]
        );
    }

    #[test]
    fn bounded_reader_preserves_bytes_and_rejects_oversized_or_nonregular_files() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("data");
        for size in [0, 653, 8502, 65536] {
            let contents: Vec<_> = (0..size).map(|index| (index % 251) as u8).collect();
            std::fs::write(&path, &contents).unwrap();
            assert_eq!(read_file(&path).unwrap(), contents);
        }
        std::fs::File::create(&path)
            .unwrap()
            .set_len(MAX_BYTES + 1)
            .unwrap();
        assert!(
            read_file(&path)
                .unwrap_err()
                .to_string()
                .contains("size limit")
        );
        std::fs::write(&path, b"regular file").unwrap();
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(read_file(&link).is_err());
        assert!(read_file(root.path()).is_err());
        let fifo = root.path().join("fifo");
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(
            read_file(&fifo)
                .unwrap_err()
                .to_string()
                .contains("regular file")
        );
    }

    fn fixture(root: &Path) -> (ExecutionRecord, ExecutionResult) {
        let mut record =
            crate::execution_fixture::record(root, "run-completion", "execution-completion", None);
        record.started_at_unix_ms = 1;
        record.finished_at_unix_ms = Some(2);
        let result = crate::execution_fixture::result(&record);
        record.state = ExecutionRecordState::Running;
        record.finished_at_unix_ms = None;
        record.write().unwrap();
        ExecutionBundle::capture(&record, &result, false)
            .unwrap()
            .write(root)
            .unwrap();
        (record, result)
    }

    #[test]
    fn large_captures_remain_readable_inline_or_as_stage_artifacts() {
        use pvisor_core::{Invocation, SessionSpec, StdioMode};
        let runtime = tokio::runtime::Runtime::new().unwrap();
        for byte in [b'a', 0] {
            let root = tempfile::tempdir().unwrap();
            let stage = root.path().join("stage");
            let input = root.path().join("input");
            let bytes = vec![byte; 12 * 1024 * 1024];
            std::fs::write(&input, &bytes).unwrap();
            let visor = crate::PVisor::builder().storage(&stage).build();
            let mut spec = SessionSpec::process("capture", "fixture", "/bin/cat");
            spec.runtime.timeout_ms = Some(15_000);
            spec.runtime.max_output_bytes = 13 * 1024 * 1024;
            let Invocation::Process(process) = &mut spec.invocation;
            process.stdout = StdioMode::Capture;
            process.args = vec![input.to_str().unwrap().into()];
            let result = runtime.block_on(async {
                visor
                    .start_session(spec)
                    .await
                    .unwrap()
                    .wait()
                    .await
                    .unwrap()
            });
            assert!(
                result.completion_error.is_none(),
                "{:?}",
                result.completion_error
            );
            assert_eq!(result.state, ExecutionState::Completed);
            let bundle = ExecutionBundle::read(&stage).unwrap();
            assert_eq!(bundle.execution.exit_code, Some(0));
            let record = ExecutionRecord::read(&stage).unwrap();
            let reopened = Completion::load(&record).unwrap().unwrap().result;
            assert_eq!(reopened.state, result.state);
            if byte == 0 {
                assert!(reopened.output.stdout_truncated && reopened.output.stdout.is_none());
                let artifact = reopened
                    .artifacts
                    .iter()
                    .find(|a| a.name == "stdout")
                    .unwrap();
                assert!(
                    bundle
                        .execution
                        .result_artifacts
                        .iter()
                        .any(|a| a.uri == artifact.uri)
                );
                assert_eq!(
                    artifact.digest,
                    Some(format!("blake3:{}", blake3::hash(&bytes)))
                );
                assert!(std::fs::read(stage.join(&artifact.uri)).unwrap() == bytes);
            } else {
                assert!(!reopened.output.stdout_truncated);
                assert!(reopened.output.stdout.unwrap().as_bytes() == bytes);
            }
        }
    }

    #[test]
    fn encoded_limit_is_inclusive_and_oversized_bundle_cannot_replace_readable_data() {
        assert!(check_size(MAX_BYTES - 1).is_ok());
        assert!(check_size(MAX_BYTES).is_ok());
        assert!(check_size(MAX_BYTES + 1).is_err());
        let root = tempfile::tempdir().unwrap();
        let (record, result) = fixture(root.path());
        Completion::commit(&record, &result).unwrap();
        let mut bundle = ExecutionBundle::read(root.path()).unwrap();
        bundle.execution.output.stdout = Some("\0".repeat(12 * 1024 * 1024));
        let error = bundle.write(root.path()).unwrap_err();
        assert!(error.is::<SizeLimit>(), "{error:#}");
        assert!(
            !error
                .downcast_ref::<crate::util::PublicationError>()
                .unwrap()
                .published
        );
        assert!(
            ExecutionBundle::read(root.path())
                .unwrap()
                .execution
                .output
                .stdout
                .is_none()
        );
    }

    #[test]
    fn record_reads_and_locked_reconciliation_share_completion_projection() {
        for committed in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let (record, result) = fixture(root.path());
            if committed {
                Completion::commit(&record, &result).unwrap();
            }
            let read = ExecutionRecord::read(root.path()).unwrap();
            let mut reconciled = record;
            reconcile(&mut reconciled).unwrap();
            assert_eq!(
                serde_json::to_value(read).unwrap(),
                serde_json::to_value(reconciled).unwrap()
            );
        }
    }

    #[test]
    fn identical_receipt_retry_requires_a_new_directory_barrier() {
        let root = tempfile::tempdir().unwrap();
        let (record, result) = fixture(root.path());
        Completion::commit(&record, &result).unwrap();
        let before = std::fs::read(root.path().join(FILENAME)).unwrap();
        let error = Completion::commit_using(&record, &result, |path| {
            assert_eq!(path, root.path());
            Err(std::io::Error::from_raw_os_error(libc::EIO).into())
        })
        .unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<std::io::Error>()
                .unwrap()
                .raw_os_error(),
            Some(libc::EIO)
        );
        assert_eq!(std::fs::read(root.path().join(FILENAME)).unwrap(), before);
        Completion::commit(&record, &result).unwrap();
        assert_eq!(std::fs::read(root.path().join(FILENAME)).unwrap(), before);
    }

    #[test]
    fn committed_receipt_is_idempotent_and_cannot_be_replaced_by_failure() {
        let root = tempfile::tempdir().unwrap();
        let (record, mut result) = fixture(root.path());
        Completion::commit(&record, &result).unwrap();
        let bytes = std::fs::read(root.path().join(FILENAME)).unwrap();
        Completion::commit(&record, &result).unwrap();
        result.state = ExecutionState::Failed;
        assert!(Completion::commit(&record, &result).is_err());
        assert_eq!(std::fs::read(root.path().join(FILENAME)).unwrap(), bytes);
        assert_eq!(
            ExecutionBundle::read(root.path()).unwrap().execution.state,
            ExecutionState::Completed
        );
    }

    #[test]
    fn absent_commit_never_turns_a_bundle_or_terminal_record_into_success() {
        for state in [
            ExecutionRecordState::Running,
            ExecutionRecordState::Completed,
        ] {
            let root = tempfile::tempdir().unwrap();
            let (mut record, _) = fixture(root.path());
            record.state = state;
            record.write().unwrap();
            assert_eq!(
                ExecutionRecord::read(root.path()).unwrap().state,
                ExecutionRecordState::Unknown
            );
            assert!(ExecutionBundle::read(root.path()).is_err());
            let (locked, _lease) = record.lock_current().unwrap();
            assert_eq!(locked.state, ExecutionRecordState::Unknown);
            assert!(locked.require_stopped().is_err());
            reconcile(&mut record).unwrap();
            assert_eq!(record.state, ExecutionRecordState::Unknown);
            assert!(record.require_stopped().is_err());
        }
    }

    #[test]
    fn committed_result_recovers_stale_record_and_rejects_changed_bundle_or_execution() {
        let root = tempfile::tempdir().unwrap();
        let (record, result) = fixture(root.path());
        Completion::commit(&record, &result).unwrap();
        let recovered = ExecutionRecord::read(root.path()).unwrap();
        assert_eq!(recovered.state, ExecutionRecordState::Completed);
        assert_eq!(recovered.finished_at_unix_ms, Some(2));
        ExecutionBundle::read(root.path()).unwrap();
        let mut foreign = record.clone();
        foreign.execution_id = Some("foreign-execution".into());
        assert!(Completion::load(&foreign).is_err());
        let path = ExecutionBundle::path(root.path());
        let original = std::fs::read(&path).unwrap();
        let mut changed = original.clone();
        changed.push(b'\n');
        std::fs::write(&path, changed).unwrap();
        assert!(
            Completion::load(&record)
                .unwrap_err()
                .to_string()
                .contains("digest")
        );
        std::fs::write(path, original).unwrap();
        assert!(Completion::load(&record).unwrap().is_some());
    }

    #[test]
    fn protocol_bundle_requires_its_binding_and_rejects_schema_downgrade() {
        let root = tempfile::tempdir().unwrap();
        let (record, result) = fixture(root.path());
        Completion::commit(&record, &result).unwrap();
        ExecutionBundle::read(root.path()).unwrap();
        let record_path = root
            .path()
            .join(super::super::registry::EXECUTION_RECORD_FILENAME);
        std::fs::remove_file(&record_path).unwrap();
        assert!(ExecutionBundle::read(root.path()).is_err());
        let mut legacy = serde_json::to_value(&record).unwrap();
        legacy["schema_version"] = 1.into();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("completion_protocol");
        std::fs::write(&record_path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(ExecutionRecord::read(root.path()).is_err());
        assert!(ExecutionBundle::read(root.path()).is_err());
        record.write().unwrap();
        let path = ExecutionBundle::path(root.path());
        let mut bundle: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        bundle["schema_version"] = serde_json::json!(4);
        std::fs::write(&path, serde_json::to_vec(&bundle).unwrap()).unwrap();
        assert!(ExecutionBundle::read(root.path()).is_err());
    }

    #[test]
    fn repeated_reads_revalidate_changed_receipt_and_matching_digest_bundle() {
        let root = tempfile::tempdir().unwrap();
        let (record, result) = fixture(root.path());
        Completion::commit(&record, &result).unwrap();
        let receipt_path = root.path().join(FILENAME);
        let bundle_path = ExecutionBundle::path(root.path());
        let receipt_bytes = std::fs::read(&receipt_path).unwrap();
        let bundle_bytes = std::fs::read(&bundle_path).unwrap();
        for _ in 0..2 {
            Completion::load(&record).unwrap().unwrap();
        }

        let mut receipt: serde_json::Value = serde_json::from_slice(&receipt_bytes).unwrap();
        receipt["result"]["state"] = serde_json::json!("failed");
        std::fs::write(&receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
        assert!(
            Completion::load(&record)
                .unwrap_err()
                .to_string()
                .contains("contradicts")
        );
        std::fs::write(&receipt_path, &receipt_bytes).unwrap();
        Completion::load(&record).unwrap().unwrap();

        let mut bundle: serde_json::Value = serde_json::from_slice(&bundle_bytes).unwrap();
        bundle["safety"]["network_non_bypassable"] = serde_json::json!(
            !bundle["safety"]["network_non_bypassable"]
                .as_bool()
                .unwrap()
        );
        let changed = serde_json::to_vec(&bundle).unwrap();
        let mut receipt: serde_json::Value = serde_json::from_slice(&receipt_bytes).unwrap();
        receipt["bundle_blake3"] = serde_json::json!(blake3::hash(&changed).to_hex().as_str());
        std::fs::write(&bundle_path, changed).unwrap();
        std::fs::write(&receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
        for _ in 0..2 {
            assert!(
                Completion::load(&record)
                    .unwrap_err()
                    .to_string()
                    .contains("safety summary")
            );
        }
        std::fs::write(&bundle_path, &bundle_bytes).unwrap();
        std::fs::write(&receipt_path, &receipt_bytes).unwrap();
        Completion::load(&record).unwrap().unwrap();
    }

    #[test]
    fn repeated_reads_recheck_current_project_scope_against_bound_bundle() {
        let root = tempfile::tempdir().unwrap();
        let (mut record, result) = fixture(root.path());
        let scope = super::super::session_service::ProjectApplyScope::capture(root.path()).unwrap();
        for bound_scope in [None, Some(scope.clone())] {
            record.project_apply_scope = bound_scope.clone();
            record.write().unwrap();
            let path = ExecutionBundle::path(root.path());
            let mut bundle: ExecutionBundle =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            bundle.project_apply_scope = bound_scope.clone();
            let bytes = serde_json::to_vec(&bundle).unwrap();
            std::fs::write(&path, &bytes).unwrap();
            let receipt = Completion {
                version: VERSION,
                result: result.clone(),
                bundle_blake3: blake3::hash(&bytes).to_hex().to_string(),
            };
            crate::util::write_private_json(&root.path().join(FILENAME), &receipt).unwrap();
            Completion::load(&record).unwrap().unwrap();
            let mut changed = scope.clone();
            changed.inode += 1;
            for current_scope in [None, Some(scope.clone()), Some(changed)] {
                record.project_apply_scope = current_scope.clone();
                record.write().unwrap();
                for _ in 0..2 {
                    let loaded = Completion::load(&record);
                    if current_scope == bound_scope {
                        loaded.unwrap().unwrap();
                        ExecutionRecord::read(root.path()).unwrap();
                    } else {
                        assert!(
                            loaded
                                .unwrap_err()
                                .to_string()
                                .contains("project apply scope")
                        );
                        assert!(ExecutionRecord::read(root.path()).is_err());
                    }
                }
            }
        }
    }

    #[test]
    fn repeated_reads_still_open_current_files_and_validate_record_identity() {
        let root = tempfile::tempdir().unwrap();
        let (mut record, result) = fixture(root.path());
        Completion::commit(&record, &result).unwrap();
        Completion::load(&record).unwrap().unwrap();
        record.execution_id = Some("foreign-execution".into());
        assert!(Completion::load(&record).is_err());
        record.execution_id = Some(result.execution_id.to_string());

        for path in [
            ExecutionBundle::path(root.path()),
            root.path().join(FILENAME),
        ] {
            let moved = path.with_extension("original");
            std::fs::rename(&path, &moved).unwrap();
            std::os::unix::fs::symlink(&moved, &path).unwrap();
            assert!(Completion::load(&record).is_err());
            std::fs::remove_file(&path).unwrap();
            std::fs::rename(moved, path).unwrap();
            Completion::load(&record).unwrap().unwrap();
        }
        std::fs::remove_file(root.path().join(FILENAME)).unwrap();
        assert!(Completion::load(&record).unwrap().is_none());
    }

    #[test]
    fn live_execution_without_completion_is_not_reconciled_as_dead() {
        let root = tempfile::tempdir().unwrap();
        let (_, _) = fixture(root.path());
        let _lease = super::super::registry::StageLease::acquire(root.path()).unwrap();
        assert_eq!(
            ExecutionRecord::read(root.path()).unwrap().state,
            ExecutionRecordState::Running
        );
    }

    #[test]
    fn terminal_projection_with_a_live_writer_still_requires_a_receipt() {
        let root = tempfile::tempdir().unwrap();
        let (mut record, result) = fixture(root.path());
        let _lease = super::super::registry::StageLease::acquire(root.path()).unwrap();
        record.state = ExecutionRecordState::Completed;
        record.finished_at_unix_ms = Some(result.finished_at_unix_ms);
        record.write().unwrap();
        assert_eq!(
            ExecutionRecord::read(root.path()).unwrap().state,
            ExecutionRecordState::Unknown
        );
        Completion::commit(&record, &result).unwrap();
        assert_eq!(
            ExecutionRecord::read(root.path()).unwrap().state,
            ExecutionRecordState::Completed
        );
    }

    #[rstest::rstest]
    fn owner_disappearing_after_status_probe_uses_offline_evidence(
        #[values(false, true)] committed: bool,
        #[values(false, true)] lifecycle: bool,
    ) {
        use crate::host_transport::{self, LiveControlRecord};
        use crate::session_service::{
            ServiceContext, SessionSelection, SessionService, StatusRequest,
        };
        use std::fs;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        use std::sync::{
            Mutex,
            atomic::{AtomicUsize, Ordering},
        };

        let stage = tempfile::tempdir().unwrap();
        let (mut record, result) = fixture(stage.path());
        let directory = host_transport::allocate_host_directory("status-exit-").unwrap();
        let path = directory.path().join("control.sock");
        let listener = host_transport::bind_instance_socket(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let metadata = fs::symlink_metadata(&path).unwrap();
        let endpoint = LiveControlRecord {
            path: path.clone(),
            device: metadata.dev(),
            inode: metadata.ino(),
            pid: unsafe { libc::getppid() } as u32,
            protocol: host_transport::INSTANCE_CONTROL_PROTOCOL.into(),
            binary: std::env::current_exe().unwrap(),
            binary_digest: "test".into(),
        };
        assert!(endpoint.is_available());
        record.live_control = Some(endpoint);
        record.write().unwrap();
        if committed {
            Completion::commit(&record, &result).unwrap();
        }
        let lease = crate::runtime::StageLease::acquire(stage.path()).unwrap();
        let owner = Mutex::new(Some((listener, lease)));
        let checks = AtomicUsize::new(0);
        let check = || {
            // exchange_checked invokes this after the availability probe.
            if checks.fetch_add(1, Ordering::Relaxed) == 1 {
                drop(owner.lock().unwrap().take().unwrap());
                fs::remove_file(&path)?;
            }
            Ok(())
        };
        let context = ServiceContext {
            check_cancelled: Some(&check),
            ..Default::default()
        };
        let request = StatusRequest {
            session: SessionSelection {
                selector: Some(stage.path().into()),
                storage: stage.path().into(),
            },
        };
        let (state, live) = if lifecycle {
            let response = SessionService::lifecycle_status(&context, request).unwrap();
            (response.state, response.live)
        } else {
            let response = SessionService::status(&context, request).unwrap();
            (response.state, response.live)
        };
        assert!(owner.lock().unwrap().is_none());
        assert!(!live);
        assert_eq!(
            state,
            if committed {
                crate::StatusState::Completed
            } else {
                crate::StatusState::Unknown
            }
        );
    }

    #[test]
    fn status_reconciles_session_state_from_the_receipt_or_marks_it_unknown() {
        use super::super::session_execution::SESSION_SCHEMA_VERSION;
        use crate::session_service::{
            ServiceContext, SessionSelection, SessionService, StatusRequest,
        };
        use crate::{Session, SessionState};
        use std::fs;
        for committed in [false, true] {
            let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
            let (record, result) = fixture(root.path());
            let mut config = crate::SessionConfig::default();
            config.task.executor = crate::TaskExecutorKind::Vm;
            let session: Session = serde_json::from_value(serde_json::json!({
                "version":SESSION_SCHEMA_VERSION,"run_id":record.session_id,"root":root.path(),
                "active_execution":record.execution_id,"owner_epoch":record.execution_id,"kind":"task","state":"running",
                "profile":{"active_stage":root.path(),"previous_stage":root.path(),
                "config":config,"spec":pvisor_core::SessionSpec::process("run-completion", "test", "true"),
                "head":null,"checkpoints":{},"requests":{},"resumes":{},"forks":{},"stores":[]}
            })).unwrap();
            session.write().unwrap();
            let session_path = root.path().join("session.json");
            let receipt_path = root.path().join(FILENAME);
            let bundle_path = ExecutionBundle::path(root.path());
            let bundle_bytes = fs::read(&bundle_path).unwrap();
            if committed {
                Completion::commit(&record, &result).unwrap();
                let receipt_bytes = fs::read(&receipt_path).unwrap();
                let mut completed = session.clone();
                completed
                    .apply(super::super::execution::SessionTransition::Completed(
                        &result,
                    ))
                    .unwrap();
                // Exercise publication after the Session transition.
                let saved = root.path().join("session-before-completion.json");
                fs::rename(&session_path, &saved).unwrap();
                fs::create_dir(&session_path).unwrap();
                fs::write(session_path.join("owned-sentinel"), b"obstruction").unwrap();
                let error = completed.write().unwrap_err();
                assert!(
                    error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|error| error.raw_os_error() == Some(libc::EISDIR)),
                    "{error:#}"
                );
                assert_eq!(
                    fs::read(session_path.join("owned-sentinel")).unwrap(),
                    b"obstruction"
                );
                assert!(Session::read(&record).is_err());
                // Root selectors consult Session metadata first and fail closed
                // while it is unreadable, rather than bypassing the obstruction.
                assert!(ExecutionRecord::read(root.path()).is_err());
                assert_eq!(fs::read(&receipt_path).unwrap(), receipt_bytes);
                assert_eq!(fs::read(&bundle_path).unwrap(), bundle_bytes);
                assert!(!fs::read_dir(root.path()).unwrap().any(|entry| {
                    entry
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".pvisor.")
                }));
                fs::remove_file(session_path.join("owned-sentinel")).unwrap();
                fs::remove_dir(&session_path).unwrap();
                fs::rename(saved, &session_path).unwrap();
                assert_eq!(
                    ExecutionRecord::read(root.path()).unwrap().state,
                    ExecutionRecordState::Completed
                );
                ExecutionBundle::read(root.path()).unwrap();
                assert_eq!(
                    Session::read(&record).unwrap().unwrap().state(),
                    SessionState::Running
                );
            }
            let receipt_bytes = committed.then(|| fs::read(&receipt_path).unwrap());
            for _ in 0..2 {
                let request = || StatusRequest {
                    session: SessionSelection {
                        selector: Some(root.path().into()),
                        storage: root.path().into(),
                    },
                };
                let context = ServiceContext::default();
                let status = SessionService::status(&context, request()).unwrap();
                let lifecycle = SessionService::lifecycle_status(&context, request()).unwrap();
                assert_eq!(lifecycle.state, status.state);
                assert_eq!(lifecycle.task.execution_id, status.record.execution_id);
                assert!(!lifecycle.writeback_checked);
                assert_eq!(
                    status.record.state,
                    if committed {
                        ExecutionRecordState::Completed
                    } else {
                        ExecutionRecordState::Unknown
                    }
                );
                assert_eq!(
                    Session::read(&record).unwrap().unwrap().state(),
                    if committed {
                        SessionState::Terminal
                    } else {
                        SessionState::Unknown
                    }
                );
            }
            if let Some(receipt_bytes) = receipt_bytes {
                let mut successor = Session::read(&record).unwrap().unwrap();
                let mut stored = serde_json::to_value(&successor).unwrap();
                stored["profile"]["active_stage"] =
                    serde_json::json!(root.path().join("executions/successor"));
                stored["profile"]["previous_stage"] = serde_json::json!(root.path());
                for state in [SessionState::Restoring, SessionState::Running] {
                    stored["state"] = serde_json::to_value(state).unwrap();
                    if state == SessionState::Running {
                        stored["active_execution"] = serde_json::json!("execution-successor");
                    }
                    successor = serde_json::from_value(stored.clone()).unwrap();
                    successor.write().unwrap();
                    let before = fs::read(&session_path).unwrap();
                    let _session = successor.lock().unwrap();
                    let _execution =
                        super::super::registry::StageLease::acquire(root.path()).unwrap();
                    for _ in 0..2 {
                        let mut original = record.clone();
                        reconcile(&mut original).unwrap();
                        assert_eq!(original.state, ExecutionRecordState::Completed);
                        assert_eq!(fs::read(&session_path).unwrap(), before);
                        assert_eq!(fs::read(&receipt_path).unwrap(), receipt_bytes);
                        assert_eq!(fs::read(&bundle_path).unwrap(), bundle_bytes);
                    }
                }
            }
        }
    }
}
