//! Drop orchestration and recorded-target authorization shared with apply_command.
use super::{ServiceContext, SessionSelection, SessionService, StageAccess, lock_selected_session};
use crate::runtime::{OverlayState, discard_overlay};
use anyhow::{Context, bail};
use std::path::{Path, PathBuf};

pub struct DropRequest {
    pub session: SessionSelection,
}
#[derive(Debug, serde::Serialize)]
pub struct MutationResponse {
    pub session_id: String,
    pub target: PathBuf,
    pub outcome: MutationOutcome,
}
#[derive(Debug, serde::Serialize)]
pub enum MutationOutcome {
    AlreadyDropped,
    Dropped,
}
impl SessionService {
    pub fn drop(
        context: &ServiceContext<'_>,
        request: DropRequest,
    ) -> anyhow::Result<MutationResponse> {
        Self::drop_matching(context, request, None)
    }

    /// Discard the complete remaining inventory only if it matches the stopped
    /// stage's review ID. Rechecks under the execution lease before committing
    /// discard. A stale or unavailable review never authorizes a new decision.
    /// As with `drop`, a committed discard may still need cleanup on retry.
    pub fn drop_reviewed(
        context: &ServiceContext<'_>,
        request: DropRequest,
        review_id: &str,
    ) -> anyhow::Result<MutationResponse> {
        Self::drop_matching(context, request, Some(review_id))
    }

    fn drop_matching(
        context: &ServiceContext<'_>,
        request: DropRequest,
        review_id: Option<&str>,
    ) -> anyhow::Result<MutationResponse> {
        let selected = Self::resolve(context, &request.session)?;
        let _session = lock_selected_session(context, &selected)?;
        let (mut record, _lease) = context.lock_stopped(&selected, StageAccess::Mutate)?;
        let overlay = record
            .overlay
            .as_ref()
            .context("this Session has no OverlayFS workspace")?;
        if pvisor_overlay_core::apply::has_pending_applies(overlay)? {
            bail!(
                "Session {} has a pending apply; explicit reconciliation is required before drop",
                record.session_id
            );
        }
        if let Some(expected) = review_id
            && overlay.state != OverlayState::Discarded
        {
            anyhow::ensure!(
                overlay.state == OverlayState::Staged,
                "drop requires a reviewable stage; check the current state"
            );
            super::apply_command::check_comparison_roots(&record, overlay)?;
            let lowers = super::apply_command::inventory_lowers(&record, overlay);
            let changes = crate::runtime::overlay_changes(overlay, lowers)?;
            let current = super::apply_command::review_plan(&record, overlay, &changes)?;
            anyhow::ensure!(
                current == expected,
                "drop plan changed; review all remaining changes again before discarding"
            );
        }
        let (generation, outcome) = match overlay.state {
            OverlayState::Discarded => (overlay.generation, MutationOutcome::AlreadyDropped),
            OverlayState::Applied => bail!(
                "Session {} was already applied; drop cannot undo changes written to {}",
                record.session_id,
                overlay.target.display()
            ),
            OverlayState::Active | OverlayState::Staged => (
                overlay
                    .generation
                    .checked_add(1)
                    .context("workspace generation exhausted")?,
                MutationOutcome::Dropped,
            ),
        };
        let overlay = record.overlay.as_mut().context("missing stage")?;
        discard_overlay(overlay)?;
        overlay.generation = generation;
        let target = overlay.target.clone();
        record
            .write()
            .context("discard committed; retry drop to publish the Run record")?;
        Ok(MutationResponse {
            session_id: record.session_id,
            target,
            outcome,
        })
    }
}

fn is_system_root(target: &Path) -> anyhow::Result<bool> {
    match target.canonicalize() {
        Ok(path) => Ok(path == Path::new("/")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            anyhow::ensure!(
                !target
                    .components()
                    .any(|part| part == std::path::Component::ParentDir),
                "recorded apply target containing '..' must already exist"
            );
            Ok(false)
        }
        Err(error) => Err(error)
            .with_context(|| format!("resolve recorded apply target {}", target.display())),
    }
}

pub(super) fn validate_recorded_apply_target(
    recorded: &Path,
    rootfs: bool,
    effective_uid: libc::uid_t,
) -> anyhow::Result<()> {
    if is_system_root(recorded)? {
        anyhow::ensure!(
            rootfs,
            "applying the system root '/' requires explicit --rootfs; review the stage first, or drop it"
        );
        anyhow::ensure!(
            effective_uid == 0,
            "--rootfs requires effective UID 0 and a root-created stage; sudo apply of another user's stage is unsupported by same-UID Session locks; recreate and review the stage as root in root-controlled storage"
        );
    } else {
        anyhow::ensure!(
            !rootfs,
            "--rootfs is only valid for a Session whose recorded target is '/'; it cannot turn a workspace stage into a system-root stage"
        );
    }
    Ok(())
}

pub(super) fn validate_rootfs_storage(stage: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let stage = stage
        .canonicalize()
        .context("resolve rootfs stage storage")?;
    for directory in stage.ancestors() {
        let metadata = std::fs::metadata(directory)?;
        anyhow::ensure!(
            metadata.is_dir() && metadata.uid() == 0 && metadata.mode() & 0o022 == 0,
            "--rootfs requires a root-created stage in root-controlled storage: {} must be root-owned and not group/world writable; sudo apply of a user stage is unsupported; recreate and review the stage as root in private storage",
            directory.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::stage_files;
    use super::*;
    use crate::runtime::session_service::{ApplyCommandRequest, ApplyCommandResponse};
    use crate::runtime::{ApplySelection, ExecutionRecord};
    use pvisor_overlay_core::apply::apply_overlay_selected;

    fn fixture(root: &Path) -> ExecutionRecord {
        for dir in ["target", "upper", "work", "merged"] {
            std::fs::create_dir(root.join(dir)).unwrap();
        }
        let record: ExecutionRecord = serde_json::from_value(serde_json::json!({
            "schema_version":1,"run_id":"effects-gap","session_id":"session",
            "execution_id":"execution","agent":"sh","pid":0,"command":["/bin/sh"],
            "state":"completed","started_at_unix_ms":1,"finished_at_unix_ms":2,
            "storage":root,"network":{},"gateway_listen":null,
            "overlay":{"id":"effects-gap","generation":7,"target":root.join("target"),
                "upper":{"upper_dir":root.join("upper"),"work_dir":root.join("work")},
                "merged_dir":root.join("merged"),"stage_dir":root,"auto_apply":false,"state":"staged"}
        })).unwrap();
        record.write().unwrap();
        record
    }
    fn session(record: &ExecutionRecord) -> SessionSelection {
        SessionSelection {
            selector: Some(record.stage_dir()),
            storage: record.storage.clone(),
        }
    }
    fn apply(record: &ExecutionRecord, rootfs: bool) -> ApplyCommandResponse {
        SessionService::apply_command(
            &ServiceContext::default(),
            ApplyCommandRequest {
                session: session(record),
                rootfs,
                all: true,
                selection: Default::default(),
                dry_run: false,
                expected_plan: None,
            },
        )
        .unwrap()
    }

    #[test]
    fn system_root_requires_opt_in_and_effective_root() {
        // Authorization only: no test writes to real '/'.
        for uid in [0, 1000] {
            assert!(
                validate_recorded_apply_target(Path::new("/"), false, uid)
                    .unwrap_err()
                    .to_string()
                    .contains("explicit --rootfs")
            );
        }
        let error = validate_recorded_apply_target(Path::new("/"), true, 1000).unwrap_err();
        assert!(error.to_string().contains("effective UID 0"));
        assert!(error.to_string().contains("same-UID Session locks"));
        validate_recorded_apply_target(Path::new("/"), true, 0).unwrap();
    }

    #[test]
    fn recorded_root_aliases_require_rootfs_and_missing_targets_are_never_created() {
        let root = tempfile::tempdir().unwrap();
        let alias = root.path().join("root-alias");
        std::os::unix::fs::symlink("/", &alias).unwrap();
        for path in [Path::new("/"), Path::new("/.."), alias.as_path()] {
            assert!(
                validate_recorded_apply_target(path, false, 0)
                    .unwrap_err()
                    .to_string()
                    .contains("explicit --rootfs")
            );
        }
        let target = root.path().join("missing/..");
        assert!(validate_recorded_apply_target(&target, false, 0).is_err());
        assert!(!root.path().join("missing").exists());
        assert!(
            validate_recorded_apply_target(root.path(), true, 0)
                .unwrap_err()
                .to_string()
                .contains("only valid")
        );
    }

    #[test]
    fn unauthorized_apply_leaves_stage_and_targets_unchanged() {
        for (recorded_root, rootfs, terminal) in [
            (true, false, false),
            (true, false, true),
            (true, true, false),
            (false, true, false),
        ] {
            let root = tempfile::tempdir().unwrap();
            let mut record = fixture(root.path());
            let overlay = record.overlay.as_mut().unwrap();
            if recorded_root {
                overlay.target = "/".into();
            }
            if terminal {
                overlay.state = OverlayState::Applied;
            }
            record.write().unwrap();
            stage_files(root.path(), &[("change", b"staged")]);
            let before = std::fs::read(root.path().join("run.json")).unwrap();
            let response = apply(&record, rootfs);
            assert_eq!(response.status, "blocked", "{:?}", response.blockers);
            assert!(response.execution.is_none());
            let reason = response.blockers.join(" ");
            assert!(
                reason.contains(if recorded_root && !rootfs {
                    "completion-bound launch contract"
                } else if recorded_root && unsafe { libc::geteuid() } != 0 {
                    "effective UID 0"
                } else if recorded_root {
                    "root-controlled storage"
                } else {
                    "only valid"
                }),
                "{reason}"
            );
            assert_eq!(std::fs::read(root.path().join("run.json")).unwrap(), before);
            assert_eq!(
                std::fs::read(root.path().join("upper/change")).unwrap(),
                b"staged"
            );
            assert!(!root.path().join("target/change").exists());
            assert!(!root.path().join("apply-ledger.json").exists());
        }
    }

    #[test]
    fn rootfs_storage_rejects_user_or_shared_ancestors() {
        let root = tempfile::tempdir().unwrap();
        assert!(validate_rootfs_storage(root.path()).is_err());
    }

    #[test]
    fn pending_batch_blocks_guarded_drop_without_changing_the_ledger_or_upper() {
        let root = tempfile::tempdir().unwrap();
        let record = fixture(root.path());
        let overlay = record.overlay.as_ref().unwrap();
        stage_files(root.path(), &[("proposal", b"proposal")]);
        let changes =
            crate::runtime::overlay_changes(overlay, std::slice::from_ref(&overlay.target))
                .unwrap();
        let id = super::super::apply_command::review_plan(&record, overlay, &changes).unwrap();
        let path = root.path().join("apply-ledger.json");
        for state in ["prepared", "target_applied"] {
            let ledger = serde_json::to_vec(&serde_json::json!({
                "schema_version":2, "records":[{
                    "schema_version":2,"apply_id":"interrupted","created_at_unix_ms":1,
                    "overlay_id":overlay.id,"overlay_generation":overlay.generation,
                    "target":overlay.target,"selection":{},"changes":changes,
                    "state":state,"remaining_changes":0
                }]
            }))
            .unwrap();
            std::fs::write(&path, &ledger).unwrap();
            let error = SessionService::drop_reviewed(
                &ServiceContext::default(),
                DropRequest {
                    session: session(&record),
                },
                &id,
            )
            .unwrap_err();
            assert!(error.to_string().contains("pending apply"), "{error:#}");
            assert_eq!(std::fs::read(&path).unwrap(), ledger);
            assert_eq!(
                std::fs::read(root.path().join("upper/proposal")).unwrap(),
                b"proposal"
            );
        }
    }

    #[test]
    fn pending_terminal_apply_blocks_runtime_and_core_recovery_keeps_original_fence() {
        use pvisor_core::overlay::ApplyRecordState;
        use pvisor_overlay_core::apply::{
            has_pending_applies, load_apply_records, recover_pending_applies,
        };
        let root = tempfile::tempdir().unwrap();
        let record = fixture(root.path());
        stage_files(root.path(), &[("change", b"staged")]);
        let mut overlay = record.overlay.clone().unwrap();
        let lowers = vec![overlay.target.clone()];
        // Fail terminal cleanup after publishing Applied, before ledger commit.
        std::fs::remove_dir(&overlay.merged_dir).unwrap();
        std::fs::write(&overlay.merged_dir, b"obstruction").unwrap();
        apply_overlay_selected(&mut overlay, &lowers, &ApplySelection::default()).unwrap_err();
        std::fs::remove_file(&overlay.merged_dir).unwrap();
        let ledger_path = root.path().join("apply-ledger.json");
        assert_eq!(
            load_apply_records(root.path()).unwrap()[0].state,
            ApplyRecordState::TargetApplied
        );
        assert!(has_pending_applies(&overlay).unwrap());
        let current = ExecutionRecord::read(root.path()).unwrap();
        assert_eq!(
            current.overlay.as_ref().unwrap().state,
            OverlayState::Applied
        );
        assert_eq!(current.overlay.as_ref().unwrap().generation, 7);
        let error = SessionService::drop(
            &ServiceContext::default(),
            DropRequest {
                session: session(&record),
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("pending apply"));
        let entries = root.path().join("preimages/entries");
        std::fs::create_dir_all(&entries).unwrap();
        let corrupt = entries.join("invalid.json");
        std::fs::write(&corrupt, b"invalid").unwrap();
        let before = std::fs::read(&ledger_path).unwrap();
        let blocked = apply(&record, false);
        assert_eq!(blocked.status, "blocked");
        assert!(blocked.blockers.join(" ").contains("pending apply"));
        assert_eq!(before, std::fs::read(&ledger_path).unwrap());
        assert!(recover_pending_applies(&mut overlay, &lowers).is_err());
        assert!(has_pending_applies(&overlay).unwrap());
        assert_eq!(
            ExecutionRecord::read(root.path())
                .unwrap()
                .overlay
                .unwrap()
                .generation,
            7
        );
        std::fs::remove_file(corrupt).unwrap();
        // Removing corruption is not authorization for runtime to recover implicitly.
        assert_eq!(apply(&record, false).status, "blocked");
        recover_pending_applies(&mut overlay, &lowers).unwrap();
        assert!(!has_pending_applies(&overlay).unwrap());
        let committed = load_apply_records(root.path()).unwrap();
        assert_eq!(committed[0].state, ApplyRecordState::Committed);
        assert_eq!(committed[0].overlay_generation, 7);
        assert_eq!(
            ExecutionRecord::read(root.path())
                .unwrap()
                .overlay
                .unwrap()
                .generation,
            8
        );
        for _ in 0..2 {
            assert_eq!(apply(&record, false).status, "no_changes");
        }
        assert_eq!(
            ExecutionRecord::read(root.path())
                .unwrap()
                .overlay
                .unwrap()
                .generation,
            8
        );
        assert_eq!(
            std::fs::read(root.path().join("target/change")).unwrap(),
            b"staged"
        );
    }

    #[test]
    fn process_death_at_run_publication_preserves_terminal_decisions() {
        use crate::runtime::registry::crash_process;
        use std::fs;

        if let Some(step) = crash_process::child() {
            let root = std::env::current_dir().unwrap();
            let record = ExecutionRecord::read(&root).unwrap();
            if root.join("drop-request").exists() {
                SessionService::drop(
                    &ServiceContext::default(),
                    DropRequest {
                        session: session(&record),
                    },
                )
                .unwrap();
            } else {
                let result = apply(&record, false);
                if step == "retry" {
                    assert_eq!(result.status, "no_changes", "{:?}", result.blockers);
                } else {
                    panic!(
                        "apply returned before the crash point: {:?}",
                        result.blockers
                    );
                }
            }
            return;
        }
        for dropping in [false, true] {
            for step in ["before-run", "after-run"] {
                let tmp = tempfile::tempdir().unwrap();
                let root = tmp.path().canonicalize().unwrap();
                fixture(&root);
                stage_files(&root, &[("change", b"candidate")]);
                if dropping {
                    fs::write(root.join("drop-request"), b"").unwrap();
                }
                crash_process::run(&root, step, true);
                let raw: ExecutionRecord =
                    serde_json::from_slice(&fs::read(root.join("run.json")).unwrap()).unwrap();
                assert_eq!(
                    raw.overlay.unwrap().generation,
                    if step == "before-run" { 7 } else { 8 }
                );
                let target = root.join("target/change");
                if dropping {
                    assert!(!target.exists());
                } else {
                    assert_eq!(fs::read(&target).unwrap(), b"candidate");
                }
                fs::write(&target, b"later host edit").unwrap();
                for _ in 0..2 {
                    crash_process::run(&root, "retry", false);
                    let current = ExecutionRecord::read(&root).unwrap().overlay.unwrap();
                    assert_eq!(current.generation, 8);
                    assert_eq!(
                        current.state,
                        if dropping {
                            OverlayState::Discarded
                        } else {
                            OverlayState::Applied
                        }
                    );
                    assert_eq!(fs::read(&target).unwrap(), b"later host edit");
                    assert!(!current.upper.path().exists());
                    let ledger = pvisor_overlay_core::apply::load_apply_records(&root).unwrap();
                    assert_eq!(ledger.len(), usize::from(!dropping));
                    assert!(!pvisor_overlay_core::apply::has_pending_applies(&current).unwrap());
                }
            }
        }
    }

    #[test]
    fn drop_resumes_after_core_publication_without_advancing_twice() {
        let root = tempfile::tempdir().unwrap();
        let record = fixture(root.path());
        std::fs::write(root.path().join("target/accepted"), b"host edit").unwrap();
        stage_files(root.path(), &[("change", b"discarded")]);
        let mut decision = record.overlay.clone().unwrap();
        decision.state = OverlayState::Discarded;
        pvisor_overlay_core::apply::write_overlay_record(&decision).unwrap();

        assert_eq!(apply(&record, false).status, "blocked");
        assert!(!root.path().join("target/change").exists());
        for _ in 0..2 {
            let response = SessionService::drop(
                &ServiceContext::default(),
                DropRequest {
                    session: session(&record),
                },
            )
            .unwrap();
            assert!(matches!(response.outcome, MutationOutcome::AlreadyDropped));
            let saved: ExecutionRecord =
                serde_json::from_slice(&std::fs::read(root.path().join("run.json")).unwrap())
                    .unwrap();
            let overlay = saved.overlay.unwrap();
            assert_eq!(overlay.generation, 8);
            assert_eq!(overlay.state, OverlayState::Discarded);
            assert!(!overlay.upper.upper_dir.exists() && !overlay.upper.work_dir.exists());
            assert_eq!(
                std::fs::read(root.path().join("target/accepted")).unwrap(),
                b"host edit"
            );
        }
    }

    #[test]
    fn core_apply_survives_missing_run_publication_and_rejects_drop() {
        let root = tempfile::tempdir().unwrap();
        let record = fixture(root.path());
        stage_files(root.path(), &[("change", b"staged")]);
        let mut overlay = record.overlay.clone().unwrap();
        let lowers = vec![overlay.target.clone()];
        apply_overlay_selected(&mut overlay, &lowers, &ApplySelection::default()).unwrap();
        let current = ExecutionRecord::read(root.path()).unwrap();
        assert_eq!(
            current.overlay.as_ref().unwrap().state,
            OverlayState::Applied
        );
        assert_eq!(current.overlay.as_ref().unwrap().generation, 8);
        let error = SessionService::drop(
            &ServiceContext::default(),
            DropRequest {
                session: session(&record),
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("already applied"));
        let response = apply(&record, false);
        assert_eq!(response.status, "no_changes");
        assert!(response.execution.is_none());
        assert_eq!(
            std::fs::read(root.path().join("target/change")).unwrap(),
            b"staged"
        );
        assert_eq!(
            ExecutionRecord::read(root.path())
                .unwrap()
                .overlay
                .unwrap()
                .state,
            OverlayState::Applied
        );
    }
}
