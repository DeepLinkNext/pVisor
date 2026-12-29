//! Conflict guarantees through the public core/apply boundary, without FUSE.
use pvisor_overlay_core::apply::{
    OverlayRecord, OverlayState, OverlayUpper, apply_overlay, write_overlay_record,
};
use pvisor_overlay_core::{
    OverlayCore, OverlayLayout, PathFingerprint, fingerprint_at, load_preimages,
};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

struct Stage {
    _temp: tempfile::TempDir,
    record: OverlayRecord,
    lowers: Vec<PathBuf>,
}
impl Stage {
    fn new(frozen: bool, composed: bool) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        let baseline = temp.path().join("baseline");
        let top = temp.path().join("top");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("value"), b"original").unwrap();
        fs::write(target.join("other"), b"unrelated").unwrap();
        let baseline_lower = frozen.then(|| {
            fs::create_dir(&baseline).unwrap();
            fs::copy(target.join("value"), baseline.join("value")).unwrap();
            fs::copy(target.join("other"), baseline.join("other")).unwrap();
            baseline.clone()
        });
        let mut lowers = vec![];
        if composed {
            fs::create_dir(&top).unwrap();
            fs::write(top.join("value"), b"visible extra layer").unwrap();
            lowers.push(top);
        }
        lowers.push(baseline_lower.as_ref().unwrap_or(&target).clone());
        let stage = temp.path().join("stage");
        let record = OverlayRecord {
            id: "read-conflict".into(),
            generation: 0,
            target,
            baseline_lower,
            upper: OverlayUpper {
                upper_dir: stage.join("upper"),
                work_dir: stage.join("work"),
            },
            merged_dir: stage.join("merged"),
            stage_dir: stage,
            excluded_paths: vec![],
            access_policy: Default::default(),
            auto_apply: false,
            auto_discard: false,
            protect_target: false,
            state: OverlayState::Staged,
        };
        Self {
            _temp: temp,
            record,
            lowers,
        }
    }
    fn core(&self, restoring: bool) -> OverlayCore {
        self.open(restoring, false)
    }
    fn open(&self, restoring: bool, immutable: bool) -> OverlayCore {
        use pvisor_overlay_core::LayerMutability;
        let layout = OverlayLayout::with_baseline(
            self.lowers.clone(),
            self.record.target.clone(),
            self.record.baseline_lower.as_deref(),
        )
        .unwrap();
        let layout = if immutable {
            let mut layers = vec![LayerMutability::Mutable; self.lowers.len()];
            *layers.last_mut().unwrap() = LayerMutability::Immutable;
            layout.with_lower_mutability(layers).unwrap()
        } else {
            layout
        };
        let open = if restoring {
            OverlayCore::open_existing_for_layout
        } else if immutable {
            OverlayCore::new_for_layout_with_compact_preimages
        } else {
            OverlayCore::new_for_layout
        };
        let core = open(
            layout,
            self.record.upper.upper_dir.clone(),
            Some(self.record.upper.work_dir.clone()),
            vec![],
            Some(self.record.stage_dir.join("preimages")),
        )
        .unwrap();
        write_overlay_record(&self.record).unwrap();
        core
    }
    fn seal(&self) {
        pvisor_overlay_core::stage::seal(
            self.record.upper.path(),
            &self.record.stage_dir.join("preimages"),
        )
        .unwrap();
    }
    fn rejected(&mut self) {
        self.seal();
        let error = apply_overlay(&mut self.record).unwrap_err();
        assert!(
            error.to_string().contains("target changed after staging"),
            "{error}"
        );
        assert_eq!(
            fs::read(self.record.target.join("value")).unwrap(),
            b"host edit"
        );
    }
}

#[test]
fn first_content_read_protects_before_and_after_copy_up_for_live_and_frozen_layouts() {
    for frozen in [false, true] {
        for composed in [false, true] {
            for edit_after_copy_up in [false, true] {
                let mut stage = Stage::new(frozen, composed);
                let core = stage.core(false);
                let path = Path::new("value");
                core.observe_read(path).unwrap();
                let visible = fs::read(core.resolve_checked(path).unwrap().unwrap().path).unwrap();
                assert_eq!(
                    visible,
                    if composed {
                        b"visible extra layer".as_slice()
                    } else {
                        b"original"
                    }
                );
                if !edit_after_copy_up {
                    fs::write(stage.record.target.join(path), b"host edit").unwrap();
                }
                let upper = core.copy_up(path).unwrap();
                if edit_after_copy_up {
                    fs::write(stage.record.target.join(path), b"host edit").unwrap();
                }
                fs::write(upper, b"agent edit based on old read").unwrap();
                drop(core);
                stage.rejected();
            }
        }
    }
}

#[test]
fn prepared_lower_fallthrough_keeps_target_baseline_through_reopen_and_apply() {
    use pvisor_overlay_core::service::FilesystemService;
    for compact in [false, true] {
        for target_changed in [false, true] {
            let mut stage = Stage::new(false, true);
            let core = stage.core(false);
            let core = if compact {
                core.with_compact_preimages().unwrap()
            } else {
                core
            };
            let service = FilesystemService::new(core);
            let path = Path::new("value");
            let original = fingerprint_at(&stage.record.target, path).unwrap();
            assert_ne!(fingerprint_at(&stage.lowers[0], path).unwrap(), original);
            let copies = service.prepare_copy_ups(&[path.into()], false).unwrap();
            let journal = stage.record.stage_dir.join("preimages");
            let observed = || {
                load_preimages(&journal)
                    .unwrap()
                    .into_iter()
                    .find(|entry| entry.relative_path() == path)
                    .unwrap()
                    .state
            };
            assert_eq!(observed(), original);
            fs::remove_file(stage.lowers[0].join(path)).unwrap();
            let guard = service.use_prepared_copy_ups(copies).unwrap();
            // The path still exists, but its selected backing changed. The
            // receipt cannot publish bytes from the now-missing higher layer.
            assert_eq!(
                service.copy_up(path).unwrap_err().raw_os_error(),
                Some(libc::EAGAIN)
            );
            assert!(!stage.record.upper.upper_dir.join(path).exists());
            drop(guard);
            assert_eq!(
                fs::read_dir(&stage.record.upper.work_dir).unwrap().count(),
                0
            );
            assert_eq!(observed(), original);
            drop(service);

            if target_changed {
                fs::write(stage.record.target.join(path), b"host edit").unwrap();
            }
            let service = FilesystemService::new(stage.core(true));
            let copies = service.prepare_copy_ups(&[path.into()], false).unwrap();
            let guard = service.use_prepared_copy_ups(copies).unwrap();
            let upper = service.copy_up(path).unwrap();
            assert_eq!(
                fs::read(&upper).unwrap(),
                if target_changed {
                    b"host edit".as_slice()
                } else {
                    b"original".as_slice()
                }
            );
            assert_eq!(observed(), original);
            fs::write(&upper, b"agent mutation").unwrap();
            drop(guard);
            drop(service);
            if target_changed {
                stage.rejected();
                assert_eq!(fs::read(&upper).unwrap(), b"agent mutation");
            } else {
                stage.seal();
                apply_overlay(&mut stage.record).unwrap();
                assert_eq!(
                    fs::read(stage.record.target.join(path)).unwrap(),
                    b"agent mutation"
                );
            }
        }
    }
}

#[test]
fn frozen_mutation_uses_target_baseline_even_without_a_prior_observation() {
    for composed in [false, true] {
        let mut stage = Stage::new(true, composed);
        let core = stage.core(false);
        fs::write(stage.record.target.join("value"), b"host edit").unwrap();
        fs::write(core.copy_up(Path::new("value")).unwrap(), b"agent edit").unwrap();
        drop(core);
        stage.rejected();
    }
}

#[test]
fn read_then_delete_rename_and_metadata_changes_keep_the_original_target() {
    for operation in ["delete", "rename", "metadata"] {
        let mut stage = Stage::new(false, false);
        let core = stage.core(false);
        let path = Path::new("value");
        core.observe_read(path).unwrap();
        fs::write(stage.record.target.join(path), b"host edit").unwrap();
        match operation {
            "delete" => core.remove(path, false).unwrap(),
            "rename" => core.rename(path, Path::new("moved"), false).unwrap(),
            _ => {
                let upper = core.prepare_metadata_change(path).unwrap();
                fs::set_permissions(upper, fs::Permissions::from_mode(0o600)).unwrap();
            }
        }
        drop(core);
        stage.rejected();
    }
}

#[test]
fn negative_lookup_survives_reopen_and_rejects_host_creation() {
    let mut stage = Stage::new(false, false);
    let core = stage.core(false);
    let missing = Path::new("missing");
    assert_eq!(
        core.metadata(missing).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    assert!(
        load_preimages(&stage.record.stage_dir.join("preimages"))
            .unwrap()
            .iter()
            .any(|p| p.relative_path() == missing && p.state == PathFingerprint::Absent)
    );
    drop(core);
    fs::write(stage.record.target.join(missing), b"new host file").unwrap();
    let core = stage.core(true);
    // The write path may resolve the new live lower, but its first observed
    // target absence must still prevent acceptance of the candidate.
    fs::write(core.copy_up(missing).unwrap(), b"agent file").unwrap();
    drop(core);
    stage.seal();
    assert!(apply_overlay(&mut stage.record).is_err());
    assert_eq!(
        fs::read(stage.record.target.join(missing)).unwrap(),
        b"new host file"
    );
}

#[test]
fn read_only_observation_survives_reopen_before_first_mutation() {
    let mut stage = Stage::new(false, false);
    let core = stage.core(false);
    core.observe_read(Path::new("value")).unwrap();
    drop(core);
    fs::write(stage.record.target.join("value"), b"host edit").unwrap();
    let core = stage.core(true);
    fs::write(core.copy_up(Path::new("value")).unwrap(), b"agent edit").unwrap();
    drop(core);
    stage.rejected();
}

#[test]
fn mutation_only_uses_current_live_target_and_unrelated_read_does_not_block_apply() {
    let mut stage = Stage::new(false, false);
    let core = stage.core(false);
    core.observe_read(Path::new("other")).unwrap();
    fs::write(stage.record.target.join("other"), b"host unrelated edit").unwrap();
    fs::write(
        stage.record.target.join("value"),
        b"host before first mutation",
    )
    .unwrap();
    let expected = fingerprint_at(&stage.record.target, Path::new("value")).unwrap();
    fs::write(core.copy_up(Path::new("value")).unwrap(), b"agent mutation").unwrap();
    assert!(
        load_preimages(&stage.record.stage_dir.join("preimages"))
            .unwrap()
            .iter()
            .any(|p| p.relative_path() == Path::new("value") && p.state == expected)
    );
    drop(core);
    stage.seal();
    apply_overlay(&mut stage.record).unwrap();
    assert_eq!(
        fs::read(stage.record.target.join("value")).unwrap(),
        b"agent mutation"
    );
    assert_eq!(
        fs::read(stage.record.target.join("other")).unwrap(),
        b"host unrelated edit"
    );
}

#[test]
fn positive_metadata_walk_does_not_create_content_observations() {
    let stage = Stage::new(false, false);
    for i in 0..1024 {
        fs::write(
            stage.record.target.join(format!("file-{i}")),
            b"metadata probe",
        )
        .unwrap();
    }
    let core = stage.core(false);
    for name in core.list_names(Path::new("")).unwrap() {
        core.metadata(Path::new(&name)).unwrap();
    }
    assert!(
        load_preimages(&stage.record.stage_dir.join("preimages"))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn composed_visible_file_keeps_an_absent_target_baseline() {
    for frozen in [false, true] {
        let mut stage = Stage::new(frozen, true);
        fs::remove_file(stage.record.target.join("value")).unwrap();
        if let Some(baseline) = &stage.record.baseline_lower {
            fs::remove_file(baseline.join("value")).unwrap();
        }
        let core = stage.core(false);
        core.observe_read(Path::new("value")).unwrap();
        assert_eq!(
            fs::read(
                core.resolve_checked(Path::new("value"))
                    .unwrap()
                    .unwrap()
                    .path
            )
            .unwrap(),
            b"visible extra layer"
        );
        fs::write(stage.record.target.join("value"), b"host edit").unwrap();
        fs::write(core.copy_up(Path::new("value")).unwrap(), b"agent edit").unwrap();
        drop(core);
        stage.rejected();
    }
}

#[test]
fn rename_destination_negative_lookup_prevents_overwriting_host_creation() {
    let mut stage = Stage::new(false, false);
    let core = stage.core(false);
    let destination = Path::new("moved");
    assert!(core.metadata(destination).is_err());
    fs::write(stage.record.target.join(destination), b"host destination").unwrap();
    core.rename(Path::new("value"), destination, false).unwrap();
    drop(core);
    stage.seal();
    assert!(apply_overlay(&mut stage.record).is_err());
    assert_eq!(
        fs::read(stage.record.target.join(destination)).unwrap(),
        b"host destination"
    );
    assert_eq!(
        fs::read(stage.record.target.join("value")).unwrap(),
        b"original"
    );
}

#[test]
fn corrupt_read_observation_fails_before_upper_mutation() {
    let stage = Stage::new(false, false);
    let core = stage.core(false);
    core.observe_read(Path::new("value")).unwrap();
    let entry = fs::read_dir(stage.record.stage_dir.join("preimages/entries"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(entry, b"interrupted observation").unwrap();
    assert_eq!(
        core.copy_up(Path::new("value")).unwrap_err().kind(),
        std::io::ErrorKind::InvalidData
    );
    assert!(!stage.record.upper.upper_dir.join("value").exists());
    assert_eq!(
        fs::read(stage.record.target.join("value")).unwrap(),
        b"original"
    );
}

#[rstest::rstest]
#[case::recorded(false)]
#[case::immutable(true)]
fn frozen_partial_apply_then_reopen_rejects_rewriting_from_the_old_view(#[case] immutable: bool) {
    use pvisor_overlay_core::apply::{ApplySelection, apply_overlay_selected};
    let mut stage = Stage::new(true, false);
    let core = stage.open(false, immutable);
    fs::write(
        core.copy_up(Path::new("value")).unwrap(),
        b"first accepted edit",
    )
    .unwrap();
    fs::write(
        core.copy_up(Path::new("other")).unwrap(),
        b"pending other edit",
    )
    .unwrap();
    drop(core);
    let selection = ApplySelection {
        paths: vec![PathBuf::from("value")],
        ..Default::default()
    };
    stage.seal();
    apply_overlay_selected(&mut stage.record, &stage.lowers, &selection).unwrap();
    assert_eq!(stage.record.state, OverlayState::Staged);
    use pvisor_overlay_core::stage::{self, StageDurability, StageRecording};
    stage::resume(
        &stage.record.stage_dir.join("preimages"),
        StageDurability::Strict,
        StageRecording::On,
    )
    .unwrap();
    assert_eq!(
        fs::read(stage.record.target.join("value")).unwrap(),
        b"first accepted edit"
    );
    let core = stage.open(true, immutable);
    core.observe_read(Path::new("value")).unwrap();
    // Pruning upper does not update the frozen lower. Keep this conservative
    // rejection: rebasing only the fingerprint would accept a stale rewrite.
    assert_eq!(
        fs::read(
            core.resolve_checked(Path::new("value"))
                .unwrap()
                .unwrap()
                .path
        )
        .unwrap(),
        b"original"
    );
    fs::write(
        core.copy_up(Path::new("value")).unwrap(),
        b"rewrite based on stale original",
    )
    .unwrap();
    drop(core);
    stage.seal();
    assert!(apply_overlay_selected(&mut stage.record, &stage.lowers, &selection).is_err());
    assert_eq!(
        fs::read(stage.record.target.join("value")).unwrap(),
        b"first accepted edit"
    );
    assert_eq!(
        fs::read(stage.record.upper.upper_dir.join("other")).unwrap(),
        b"pending other edit"
    );
}

#[test]
fn denied_hardlink_alias_is_not_a_negative_lookup_or_content_observation() {
    let stage = Stage::new(false, false);
    fs::hard_link(
        stage.record.target.join("value"),
        stage.record.target.join("alias"),
    )
    .unwrap();
    let core = stage.core(false).with_access_policy(
        &pvisor_overlay_core::FileAccessPolicy::new(vec!["value".into()], vec![]).unwrap(),
    );
    assert_eq!(
        core.resolve_checked(Path::new("alias"))
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EACCES)
    );
    assert_eq!(
        core.metadata(Path::new("alias"))
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EACCES)
    );
    assert_eq!(
        core.observe_read(Path::new("alias"))
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EACCES)
    );
    assert!(
        load_preimages(&stage.record.stage_dir.join("preimages"))
            .unwrap()
            .is_empty()
    );
    assert!(!stage.record.upper.upper_dir.join("alias").exists());
}

fn assert_snapshot_only(dir: &Path) {
    assert!(dir.join("workspace-v1").is_file());
    for file in ["log-v2", "entries", "complete-v1", "sealed-v1"] {
        assert!(!dir.join(file).exists(), "{file}");
    }
}

fn indexed(stage: &Stage) -> (OverlayCore, PathBuf) {
    use sha2::{Digest, Sha256};
    let hash = |bytes: &[u8]| -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };
    let bytes = pvisor_overlay_core::encode_content_index([
        (Path::new("value"), hash(b"original").as_str()),
        (Path::new("other"), hash(b"unrelated").as_str()),
    ])
    .unwrap();
    let receipt = stage.record.stage_dir.join("content");
    let core = stage.open(false, true);
    fs::write(&receipt, &bytes).unwrap();
    let core = core
        .with_immutable_content_index(stage.lowers.last().unwrap(), receipt.clone(), &hash(&bytes))
        .unwrap();
    (core, receipt)
}

#[rstest::rstest]
#[case::direct(false)]
#[case::composed(true)]
fn immutable_baseline_is_resolved_once_across_checkpoint_branch_and_resume(#[case] composed: bool) {
    use pvisor_overlay_core::apply::{ApplySelection, ImmutableWorkspace, apply_overlay_selected};
    use pvisor_overlay_core::stage::{self, StageDurability, StageRecording};
    let mut stage = Stage::new(true, composed);
    let dir = stage.record.stage_dir.join("preimages");
    let (core, receipt) = indexed(&stage);
    let manifest = dir.join("workspace-v1");
    let before = fs::read(&manifest).unwrap();
    for name in ["value", "other", "value"] {
        core.observe_read(Path::new(name)).unwrap();
        fs::write(core.copy_up(Path::new(name)).unwrap(), b"proposal").unwrap();
    }
    core.sync_preimages().unwrap();
    assert_eq!(before, fs::read(&manifest).unwrap());
    assert!(load_preimages(&dir).unwrap().is_empty());
    assert_snapshot_only(&dir);
    stage.record.state = OverlayState::Active;
    drop(ImmutableWorkspace::capture(&stage.record).unwrap());
    fs::remove_file(receipt).unwrap();
    drop(ImmutableWorkspace::capture(&stage.record).unwrap());
    drop(core);
    stage.record.state = OverlayState::Staged;
    stage.seal();
    let baseline = load_preimages(&dir).unwrap();
    assert_eq!(baseline.len(), 2);
    assert_eq!(
        baseline[1].state,
        fingerprint_at(stage.lowers.last().unwrap(), Path::new("value")).unwrap()
    );
    let target = stage.record.target.join("value");
    let selection = ApplySelection {
        paths: vec!["value".into()],
        ..Default::default()
    };
    fs::write(&target, b"host edit").unwrap();
    assert!(apply_overlay_selected(&mut stage.record, &stage.lowers, &selection).is_err());
    assert_eq!(fs::read(&target).unwrap(), b"host edit");
    fs::write(&target, b"original").unwrap();
    apply_overlay_selected(&mut stage.record, &stage.lowers, &selection).unwrap();
    let cp = stage.record.stage_dir.join("checkpoint");
    let child = stage.record.stage_dir.join("branch");
    fs::create_dir(&cp).unwrap();
    fs::create_dir(&child).unwrap();
    ImmutableWorkspace::capture(&stage.record)
        .unwrap()
        .checkpoint(&cp)
        .unwrap();
    ImmutableWorkspace::branch(
        &cp.join("upper"),
        &cp.join("preimages"),
        &child.join("upper"),
        &child.join("preimages"),
    )
    .unwrap();
    stage::resume(&dir, StageDurability::Strict, StageRecording::On).unwrap();
    let core = stage.open(true, true);
    fs::write(core.copy_up(Path::new("other")).unwrap(), b"next").unwrap();
    drop(core);
    stage.seal();
    for journal in [dir, cp.join("preimages"), child.join("preimages")] {
        assert_snapshot_only(&journal);
        assert_eq!(load_preimages(&journal).unwrap(), baseline[..1]);
    }
    assert_eq!(fs::read(target).unwrap(), b"proposal");
}

#[test]
fn corrupt_receipt_prevents_snapshot_seal_without_falling_back_to_file_hashes() {
    let stage = Stage::new(true, false);
    let (core, receipt) = indexed(&stage);
    core.copy_up(Path::new("value")).unwrap();
    drop(core);
    let dir = stage.record.stage_dir.join("preimages");
    fs::write(receipt, b"corrupt").unwrap();
    assert!(pvisor_overlay_core::stage::seal(stage.record.upper.path(), &dir).is_err());
    assert!(pvisor_overlay_core::stage::require_sealed(&dir).is_err());
    assert_snapshot_only(&dir);
}

#[rstest::rstest]
#[case::swapped_root("root")]
#[case::mixed("log-v2")]
#[case::corrupt("workspace-v1")]
fn snapshot_rejects_ambiguous_storage_and_source(#[case] change: &str) {
    use pvisor_overlay_core::stage::{self, StageDurability, StageRecording};
    let mut stage = Stage::new(true, false);
    let dir = stage.record.stage_dir.join("preimages");
    stage.open(false, true).copy_up(Path::new("value")).unwrap();
    stage.seal();
    if change == "root" {
        let root = stage.lowers.last().unwrap();
        fs::rename(root, root.with_file_name("old")).unwrap();
        fs::create_dir(root).unwrap();
    } else {
        fs::write(dir.join(change), b"bad").unwrap();
    }
    assert!(apply_overlay(&mut stage.record).is_err());
    assert!(stage::resume(&dir, StageDurability::Strict, StageRecording::On).is_err());
    assert_eq!(
        fs::read(stage.record.target.join("value")).unwrap(),
        b"original"
    );
}

#[test]
fn immutable_directory_whiteout_still_protects_displaced_descendants() {
    let mut stage = Stage::new(true, false);
    for root in [&stage.record.target, stage.lowers.last().unwrap()] {
        let dir = root.join("dir");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("file"), b"original").unwrap();
        fs::File::open(dir)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
    }
    let core = stage.open(false, true);
    core.remove(Path::new("dir/file"), false).unwrap();
    core.remove(Path::new("dir"), true).unwrap();
    drop(core);
    stage.seal();
    let entries = load_preimages(&stage.record.stage_dir.join("preimages")).unwrap();
    assert!(entries.iter().any(|entry| entry.path == b"dir/file"));
    let file = stage.record.target.join("dir/file");
    fs::write(&file, b"later").unwrap();
    assert!(apply_overlay(&mut stage.record).is_err());
    assert_eq!(fs::read(&file).unwrap(), b"later");
    fs::write(&file, b"original").unwrap();
    apply_overlay(&mut stage.record).unwrap();
    assert!(!file.exists());
}

#[test]
fn immutable_inspection_compares_with_target_baseline_before_and_after_sealing() {
    use pvisor_overlay_core::apply::{ChangeKind, overlay_changes};
    let mut stage = Stage::new(true, true);
    fs::write(stage.lowers[0].join("extra"), b"higher layer").unwrap();
    let core = stage.open(false, true);
    fs::write(core.copy_up(Path::new("extra")).unwrap(), b"proposal").unwrap();
    drop(core);
    let active = overlay_changes(&stage.record, &stage.lowers).unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].kind, ChangeKind::Added);
    let dir = stage.record.stage_dir.join("preimages");
    assert!(load_preimages(&dir).unwrap().is_empty());
    stage.seal();
    assert_eq!(
        overlay_changes(&stage.record, &stage.lowers).unwrap(),
        active
    );
    fs::write(stage.record.target.join("extra"), b"created").unwrap();
    assert!(apply_overlay(&mut stage.record).is_err());
    assert_eq!(
        fs::read(stage.record.target.join("extra")).unwrap(),
        b"created"
    );
}

#[test]
fn immutable_writer_lock_survives_manifest_replacement_and_releases_on_drop() {
    use pvisor_overlay_core::{LayerMutability, stage};
    let stage = Stage::new(true, false);
    let dir = stage.record.stage_dir.join("preimages");
    let (core, _) = indexed(&stage);
    core.copy_up(Path::new("value")).unwrap();
    let reopen = || {
        let layout = OverlayLayout::with_baseline(
            stage.lowers.clone(),
            stage.record.target.clone(),
            stage.record.baseline_lower.as_deref(),
        )
        .unwrap()
        .with_lower_mutability(vec![LayerMutability::Immutable])
        .unwrap();
        OverlayCore::open_existing_for_layout(
            layout,
            stage.record.upper.path().to_owned(),
            Some(stage.record.upper.work_dir.clone()),
            vec![],
            Some(dir.clone()),
        )
    };
    assert_eq!(reopen().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(
        stage::seal(stage.record.upper.path(), &dir)
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(load_preimages(&dir).unwrap().is_empty());
    drop(core);
    drop(reopen().unwrap());
    stage.seal();
    assert_snapshot_only(&dir);
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn complete_index(stage: &Stage) -> (OverlayCore, PathBuf) {
    use pvisor_overlay_core::{LayerMutability, encode_workspace_index};
    let root = stage.lowers.last().unwrap();
    let bytes = encode_workspace_index(
        root,
        [
            (Path::new("value"), sha256(b"original").as_str()),
            (Path::new("other"), sha256(b"unrelated").as_str()),
        ],
    )
    .unwrap();
    let file = root.with_file_name("inventory.json");
    fs::write(&file, &bytes).unwrap();
    let layout = OverlayLayout::with_baseline(
        stage.lowers.clone(),
        stage.record.target.clone(),
        Some(root),
    )
    .unwrap()
    .with_lower_mutability(vec![LayerMutability::Immutable])
    .unwrap()
    .with_workspace_index(file.clone(), sha256(&bytes))
    .unwrap();
    let core = OverlayCore::new_for_layout_with_compact_preimages(
        layout,
        stage.record.upper.upper_dir.clone(),
        Some(stage.record.upper.work_dir.clone()),
        vec![],
        Some(stage.record.stage_dir.join("preimages")),
    )
    .unwrap();
    write_overlay_record(&stage.record).unwrap();
    (core, file)
}

#[test]
fn immutable_alias_keeps_the_proposed_spelling_without_copying_the_fingerprint() {
    let mut stage = Stage::new(true, false);
    if !stage.lowers[0].join("VALUE").exists() {
        return;
    }
    let (core, _) = complete_index(&stage);
    fs::write(core.copy_up(Path::new("VALUE")).unwrap(), b"proposal").unwrap();
    drop(core);
    stage.seal();
    let expected = load_preimages(&stage.record.stage_dir.join("preimages")).unwrap();
    assert_eq!(expected[0].path, b"VALUE");
    apply_overlay(&mut stage.record).unwrap();
    let ledger = fs::read_to_string(stage.record.stage_dir.join("apply-ledger.json")).unwrap();
    assert!(!ledger.contains(&sha256(b"original")));
    let records = pvisor_overlay_core::apply::load_apply_records(&stage.record.stage_dir).unwrap();
    assert_eq!(records[0].preimages, expected);
}

#[test]
fn immutable_transactions_reference_the_shared_index_even_after_resume() {
    use pvisor_overlay_core::{
        apply::{ApplySelection, ImmutableWorkspace, apply_overlay_selected, load_apply_records},
        stage::{self, StageDurability, StageRecording},
    };
    let mut stage = Stage::new(true, false);
    let (core, index) = complete_index(&stage);
    let original = fs::read(&index).unwrap();
    for name in ["value", "other"] {
        fs::write(core.copy_up(Path::new(name)).unwrap(), b"proposal").unwrap();
    }
    drop(core);
    stage.seal();
    let dir = stage.record.stage_dir.join("preimages");
    let selection = ApplySelection {
        paths: vec!["value".into()],
        ..Default::default()
    };
    apply_overlay_selected(&mut stage.record, &stage.lowers, &selection).unwrap();
    let cp = stage.record.stage_dir.join("cp");
    let fork = stage.record.stage_dir.join("fork");
    fs::create_dir(&cp).unwrap();
    fs::create_dir(&fork).unwrap();
    ImmutableWorkspace::capture(&stage.record)
        .unwrap()
        .checkpoint(&cp)
        .unwrap();
    ImmutableWorkspace::branch(
        &cp.join("upper"),
        &cp.join("preimages"),
        &fork.join("upper"),
        &fork.join("preimages"),
    )
    .unwrap();
    for journal in [&dir, &cp.join("preimages"), &fork.join("preimages")] {
        assert_snapshot_only(journal);
        assert!(!journal.join("baseline-v1").exists());
        let raw = fs::read(journal.join("workspace-v1")).unwrap();
        for hash in [sha256(b"original"), sha256(b"unrelated")] {
            assert!(
                !raw.windows(hash.len())
                    .any(|bytes| bytes == hash.as_bytes())
            );
        }
    }
    stage::resume(&dir, StageDurability::Strict, StageRecording::On).unwrap();
    drop(stage.open(true, true));
    stage.seal();
    apply_overlay(&mut stage.record).unwrap();
    let ledger = fs::read_to_string(stage.record.stage_dir.join("apply-ledger.json")).unwrap();
    assert!(!ledger.contains(&sha256(b"original")) && !ledger.contains(&sha256(b"unrelated")));
    let records = load_apply_records(&stage.record.stage_dir).unwrap();
    assert_eq!(records.len(), 2);
    for (record, path) in records.iter().zip(["value", "other"]) {
        assert_eq!(record.preimages.len(), 1);
        assert_eq!(
            record.preimages[0].state,
            fingerprint_at(stage.lowers.last().unwrap(), Path::new(path)).unwrap()
        );
    }
    assert_eq!(fs::read(index).unwrap(), original);
}

#[rstest::rstest]
#[case::removed(false)]
#[case::rewritten(true)]
fn immutable_index_must_stay_authenticated_after_a_warm_lookup(#[case] rewrite: bool) {
    let mut stage = Stage::new(true, false);
    let (core, index) = complete_index(&stage);
    fs::write(core.copy_up(Path::new("value")).unwrap(), b"proposal").unwrap();
    drop(core);
    stage.seal();
    let dir = stage.record.stage_dir.join("preimages");
    let manifest = fs::read(dir.join("workspace-v1")).unwrap();
    assert_eq!(load_preimages(&dir).unwrap().len(), 1);
    if rewrite {
        let mut bytes = fs::read(&index).unwrap();
        bytes[0] ^= 1;
        fs::write(&index, bytes).unwrap();
    } else {
        fs::remove_file(&index).unwrap();
    }
    assert!(apply_overlay(&mut stage.record).is_err());
    assert!(pvisor_overlay_core::stage::require_sealed(&dir).is_err());
    assert_eq!(manifest, fs::read(dir.join("workspace-v1")).unwrap());
    assert_eq!(
        fs::read(stage.record.target.join("value")).unwrap(),
        b"original"
    );
}

#[test]
fn local_index_is_shared_across_checkpoints_and_rebased_directory_survives_branch() {
    use pvisor_overlay_core::apply::{ApplySelection, ImmutableWorkspace, apply_overlay_selected};
    use std::os::unix::fs::MetadataExt;
    let mut stage = Stage::new(true, false);
    for root in [&stage.record.target, stage.lowers.last().unwrap()] {
        let dir = root.join("dir");
        fs::create_dir(&dir).unwrap();
        for name in ["a", "b"] {
            fs::write(dir.join(name), name).unwrap();
        }
        fs::File::open(&dir)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
    }
    let core = stage.open(false, true);
    for name in ["dir/a", "dir/b"] {
        fs::write(core.copy_up(Path::new(name)).unwrap(), b"proposal").unwrap();
    }
    drop(core);
    stage.seal();
    let journal = stage.record.stage_dir.join("preimages");
    let inode = fs::metadata(journal.join("baseline-v1")).unwrap().ino();
    let selection = ApplySelection {
        paths: vec!["dir/a".into()],
        ..Default::default()
    };
    apply_overlay_selected(&mut stage.record, &stage.lowers, &selection).unwrap();
    let cp = stage.record.stage_dir.join("cp");
    let child = stage.record.stage_dir.join("child");
    fs::create_dir(&cp).unwrap();
    fs::create_dir(&child).unwrap();
    ImmutableWorkspace::capture(&stage.record)
        .unwrap()
        .checkpoint(&cp)
        .unwrap();
    ImmutableWorkspace::branch(
        &cp.join("upper"),
        &cp.join("preimages"),
        &child.join("upper"),
        &child.join("preimages"),
    )
    .unwrap();
    let expected = fingerprint_at(&stage.record.target, Path::new("dir")).unwrap();
    for dir in [cp.join("preimages"), child.join("preimages")] {
        assert_eq!(fs::metadata(dir.join("baseline-v1")).unwrap().ino(), inode);
        let rows = load_preimages(&dir).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].state, expected);
        assert_eq!(rows[1].path, b"dir/b");
    }
    let mut fork = stage.record.clone();
    fork.stage_dir = child.clone();
    fork.upper.upper_dir = child.join("upper");
    fork.upper.work_dir = child.join("work");
    fork.merged_dir = child.join("merged");
    write_overlay_record(&fork).unwrap();
    apply_overlay(&mut fork).unwrap();
    assert_eq!(
        fs::read(stage.record.target.join("dir/b")).unwrap(),
        b"proposal"
    );
}
