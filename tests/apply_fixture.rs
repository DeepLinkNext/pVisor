//! Pending writeback evidence for command admission tests.
use pvisor_core::overlay::{
    APPLY_LEDGER_SCHEMA_VERSION, ApplyRecord, ApplyRecordState, OverlayRecord,
};

pub fn write_pending(overlay: &OverlayRecord, id: &str) {
    #[derive(serde::Serialize)]
    struct Ledger {
        schema_version: u32,
        records: [ApplyRecord; 1],
    }
    let intent = ApplyRecord {
        schema_version: APPLY_LEDGER_SCHEMA_VERSION,
        apply_id: id.into(),
        created_at_unix_ms: 1,
        overlay_id: overlay.id.clone(),
        overlay_generation: overlay.generation,
        target: overlay.target.clone(),
        selection: Default::default(),
        changes: vec![],
        planned_paths: vec![],
        preimages: vec![],
        state: ApplyRecordState::Prepared,
        remaining_changes: 0,
    };
    let ledger = Ledger {
        schema_version: APPLY_LEDGER_SCHEMA_VERSION,
        records: [intent],
    };
    std::fs::write(
        overlay.stage_dir.join("apply-ledger.json"),
        serde_json::to_vec(&ledger).unwrap(),
    )
    .unwrap();
}
