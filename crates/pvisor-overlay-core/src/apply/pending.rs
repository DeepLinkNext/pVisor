//! Evidence for the single in-flight batch, persisted atomically with its phase.
use super::{
    ApplyRecord, ApplyRecordState, ChangeSet, OverlayError, OverlayRecord, OverlayState,
    ProjectApplyBoundary,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, io, os::unix::fs::MetadataExt};

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct PendingApply {
    upper: (u64, u64),
    target: (u64, u64),
    log_end: Option<u64>,
    changeset: String,
    journal: (u64, u64),
    pub(super) directories: Vec<super::PathPreimage>,
    digest: [u8; 32],
}

fn directory_id(metadata: fs::Metadata) -> Result<(u64, u64), OverlayError> {
    if !metadata.is_dir() {
        return Err(OverlayError::InvalidState(
            "invalid apply backing directory".into(),
        ));
    }
    Ok((metadata.dev(), metadata.ino()))
}

impl PendingApply {
    pub(super) fn capture(
        overlay: &OverlayRecord,
        apply: &ApplyRecord,
        boundary: Option<&ProjectApplyBoundary>,
        changeset: String,
        directories: Vec<super::PathPreimage>,
    ) -> Result<Self, OverlayError> {
        let journal = overlay.stage_dir.join("preimages");
        let log_end = if crate::core::compact_preimages(&journal)? {
            Some(fs::symlink_metadata(journal.join(crate::core::PREIMAGE_LOG_NAME))?.len())
        } else {
            None
        };
        let mut pending = Self {
            changeset,
            directories,
            journal: super::changeset::identity(&journal)?,
            upper: directory_id(fs::symlink_metadata(overlay.upper.path())?)?,
            target: directory_id(fs::metadata(&overlay.target)?)?,
            log_end,
            digest: [0; 32],
        };
        pending.digest = pending.digest(apply, boundary)?;
        Ok(pending)
    }

    pub(super) fn same_backing(&self, other: &Self) -> bool {
        self.upper == other.upper
            && self.target == other.target
            && self.changeset == other.changeset
            && self.log_end == other.log_end
            && self.journal == other.journal
    }

    fn digest(
        &self,
        apply: &ApplyRecord,
        boundary: Option<&ProjectApplyBoundary>,
    ) -> Result<[u8; 32], OverlayError> {
        let mut hash = Sha256::new();
        hash.update(
            serde_json::to_vec(&(
                apply,
                boundary,
                self.upper,
                self.target,
                self.log_end,
                &self.changeset,
                self.journal,
                &self.directories,
            ))
            .map_err(io::Error::other)?,
        );
        Ok(hash.finalize().into())
    }

    pub(super) fn verify(
        &self,
        overlay: &OverlayRecord,
        apply: &ApplyRecord,
        boundary: Option<&ProjectApplyBoundary>,
    ) -> Result<(), OverlayError> {
        let set = ChangeSet::require(overlay)?;
        let upper_matches = match fs::symlink_metadata(overlay.upper.path()) {
            Ok(meta) => directory_id(meta)? == self.upper,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                apply.state == ApplyRecordState::TargetApplied
                    && overlay.state == OverlayState::Applied
            }
            Err(error) => return Err(error.into()),
        };
        if !upper_matches
            || set.id != self.changeset
            || super::changeset::identity(&overlay.stage_dir.join("preimages"))? != self.journal
            || directory_id(fs::metadata(&overlay.target)?)? != self.target
            || self.digest(apply, boundary)? != self.digest
        {
            return Err(OverlayError::InvalidState(
                "inconsistent prepared apply intent or changed backing".into(),
            ));
        }
        if apply.state == ApplyRecordState::Prepared {
            set.verify(
                overlay.upper.path(),
                &apply.changes,
                &super::upper_inventory(overlay.upper.path())?,
            )
            .map_err(|e| {
                OverlayError::InvalidState(format!("inconsistent prepared apply backing: {e}"))
            })?;
        }
        crate::stage::check_sealed(&overlay.stage_dir.join("preimages"), self.log_end)?
            .1
            .check_record(overlay)?;
        Ok(())
    }
}
