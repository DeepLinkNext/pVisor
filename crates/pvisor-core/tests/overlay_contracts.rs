use pvisor_core::overlay::{
    ApplyRecord, ApplyRecordState, OverlayRecord, OverlayState, PathPreimage,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

fn assert_wire_roundtrip<T: Serialize + DeserializeOwned>(wire: Value) {
    let decoded: T = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), wire);
}

#[test]
fn overlay_records_keep_optional_defaults() {
    let overlay: OverlayRecord = serde_json::from_value(json!({
        "id": "overlay-1", "target": "/target",
        "upper": { "upper_dir": "/stage/upper", "work_dir": "/stage/work"},
        "merged_dir": "/stage/merged", "stage_dir": "/stage",
        "auto_apply": false, "state": "staged"
    }))
    .unwrap();
    assert_eq!(
        serde_json::to_value(&overlay.upper).unwrap(),
        json!({"upper_dir": "/stage/upper", "work_dir": "/stage/work"})
    );
    assert_eq!(overlay.generation, 0);
    assert_eq!(overlay.state, OverlayState::Staged);
    assert!(overlay.excluded_paths.is_empty());
    assert!(!overlay.auto_discard && !overlay.protect_target);
}

#[test]
fn apply_records_require_supported_versions_and_explicit_phases() {
    for schema_version in [2, 3] {
        for (state, spelling) in [
            (ApplyRecordState::Prepared, "prepared"),
            (ApplyRecordState::TargetApplied, "target_applied"),
            (ApplyRecordState::Committed, "committed"),
        ] {
            let wire = json!({
                "schema_version": schema_version, "apply_id": "apply-1", "created_at_unix_ms": 123,
                "overlay_id": "overlay-1", "target": "/target", "selection": {},
                "changes": [{"path": "a", "kind": "added", "new_type": "file"}],
                "state": spelling, "remaining_changes": 0
            });
            let record: ApplyRecord = serde_json::from_value(wire.clone()).unwrap();
            assert_eq!(record.state, state);
            assert_eq!(record.overlay_generation, 0);
            assert!(record.selection.is_all());
            assert!(record.preimages.is_empty() && record.planned_paths.is_empty());
            let mut encoded = serde_json::to_value(&record).unwrap();
            assert_eq!(encoded["overlay_generation"], 0);
            encoded
                .as_object_mut()
                .unwrap()
                .remove("overlay_generation");
            assert_eq!(encoded, wire);
            encoded.as_object_mut().unwrap().remove("state");
            assert!(serde_json::from_value::<ApplyRecord>(encoded).is_err());
        }
    }
}

#[test]
fn preimages_preserve_all_fingerprint_shapes_and_raw_path_bytes() {
    for state in [
        json!({"kind": "absent"}),
        json!({"kind": "file", "sha256": "abc", "mode": 420, "uid": 1, "gid": 2}),
        json!({"kind": "directory", "mode": 493, "uid": 1, "gid": 2,
            "mtime_seconds": 123, "mtime_nanoseconds": 456}),
        json!({"kind": "symlink", "target": [255, 97], "uid": 1, "gid": 2}),
        json!({"kind": "other", "mode": 4480, "uid": 1, "gid": 2, "rdev": 7}),
    ] {
        let wire = json!({"path": [100, 47, 255], "state": state});
        assert_wire_roundtrip::<PathPreimage>(wire.clone());
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let preimage: PathPreimage = serde_json::from_value(wire).unwrap();
            assert_eq!(
                preimage.relative_path().as_os_str().as_bytes(),
                &[100, 47, 255]
            );
        }
    }
}
