//! The seal owns the proposal. Ledger decisions select a view of it.
use super::{
    ApplyLedger, ApplyRecordState, ChangeEntry, ChangeEntryType, ChangeKind, OPAQUE_WHITEOUT,
    OverlayError, OverlayRecord, WHITEOUT_PREFIX, classify, copy_snapshot_metadata, fingerprint_at,
    path_digest, upper_inventory,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs::{self, File},
    io,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};

#[derive(Serialize, Deserialize)]
pub(crate) struct ChangeSet {
    pub(super) id: String,
    pub(super) changes: Vec<ChangeEntry>,
    payloads: BTreeMap<String, [u8; 32]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    journal_digest: Option<[u8; 32]>,
}

// Snapshots preserve link groups but allocate fresh inodes.
fn link_groups(entries: &[super::UpperEntry]) -> BTreeMap<PathBuf, [u8; 32]> {
    let mut result = BTreeMap::new();
    for mut paths in super::upper_hard_link_groups(entries) {
        paths.sort();
        let mut hash = Sha256::new();
        for path in &paths {
            hash.update(path_digest(path));
        }
        let group: [u8; 32] = hash.finalize().into();
        result.extend(paths.into_iter().map(|path| (path, group)));
    }
    result
}

fn backing_path(change: &ChangeEntry) -> Result<PathBuf, OverlayError> {
    let mut path = change.relative_path();
    if change.kind == ChangeKind::Deleted {
        let mut marker = OsString::from(WHITEOUT_PREFIX);
        marker.push(
            path.file_name()
                .ok_or_else(|| OverlayError::InvalidState("root whiteout".into()))?,
        );
        path.set_file_name(marker);
    }
    Ok(path)
}

fn payload(
    upper: &Path,
    change: &ChangeEntry,
    links: &BTreeMap<PathBuf, [u8; 32]>,
) -> Result<[u8; 32], OverlayError> {
    let path = backing_path(change)?;
    let entry = upper.join(&path);
    let meta = fs::symlink_metadata(&entry)?;
    let state = fingerprint_at(upper, &path)?;
    let opaque = meta.is_dir() && crate::is_opaque_directory(&entry);
    let link = links.get(&path);
    let bytes = serde_json::to_vec(&(link, meta.mtime(), meta.mtime_nsec(), state, opaque))
        .map_err(io::Error::other)?;
    Ok(Sha256::digest(bytes).into())
}

impl ChangeSet {
    pub(crate) fn capture(
        upper: &Path,
        workspace: &mut super::baseline::Workspace,
    ) -> Result<Self, OverlayError> {
        let entries = upper_inventory(upper)?;
        workspace.prepare()?;
        let changes = classify(upper, workspace, &[], &entries)?;
        let links = link_groups(&entries);
        let mut payloads = BTreeMap::new();
        for change in &changes {
            payloads.insert(
                path_digest(&change.relative_path()),
                payload(upper, change, &links)?,
            );
        }
        Ok(Self {
            id: uuid::Uuid::new_v4().to_string(),
            changes,
            payloads,
            journal_digest: workspace.journal_digest()?,
        })
    }

    pub(super) fn read(record: &OverlayRecord) -> Result<Option<Self>, OverlayError> {
        Ok(crate::stage::read_changeset(
            &record.stage_dir.join("preimages"),
        )?)
    }

    pub(super) fn require(record: &OverlayRecord) -> Result<Self, OverlayError> {
        Self::read(record)?
            .ok_or_else(|| OverlayError::InvalidState("missing sealed changeset".into()))
    }

    pub(super) fn remaining(
        mut self,
        ledger: &ApplyLedger,
    ) -> Result<Vec<ChangeEntry>, OverlayError> {
        self.select(ledger)?;
        Ok(self.changes)
    }

    pub(super) fn select(&mut self, ledger: &ApplyLedger) -> Result<(), OverlayError> {
        let Some(source) = &ledger.source else {
            return Ok(());
        };
        if source.id != self.id {
            return Ok(());
        }
        let records = ledger
            .records
            .get(source.start..)
            .ok_or_else(|| OverlayError::InvalidState("invalid changeset history".into()))?;
        let accepted = records
            .iter()
            .filter(|r| r.state != ApplyRecordState::Prepared)
            .flat_map(|r| &r.planned_paths)
            .collect::<BTreeSet<_>>();
        self.changes
            .retain(|change| !accepted.contains(&change.relative_path()));
        Ok(())
    }

    pub(crate) fn verify_baseline(
        &self,
        workspace: &super::baseline::Workspace,
    ) -> Result<(), OverlayError> {
        if self.journal_digest != workspace.journal_digest()? {
            return Err(OverlayError::InvalidState(
                "workspace observations changed".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn detach(&mut self, workspace: &super::baseline::Workspace) -> io::Result<()> {
        self.journal_digest = workspace.journal_digest()?;
        self.id = uuid::Uuid::new_v4().to_string();
        let keep = self
            .changes
            .iter()
            .map(|change| path_digest(&change.relative_path()))
            .collect::<BTreeSet<_>>();
        self.payloads.retain(|key, _| keep.contains(key));
        Ok(())
    }

    pub(super) fn materialize(
        &self,
        source: &Path,
        destination: &Path,
    ) -> Result<(), OverlayError> {
        let mut links = std::collections::HashMap::new();
        project(source, destination, &self.changes, |from, to| {
            super::snapshot_entry_raw(from, to, &mut links)
        })
    }

    pub(super) fn link(&self, source: &Path, destination: &Path) -> Result<(), OverlayError> {
        project(source, destination, &self.changes, |from, to| {
            fs::hard_link(from, to)?;
            Ok(())
        })
    }

    pub(super) fn validate_layout(
        &self,
        entries: &[super::UpperEntry],
    ) -> Result<(), OverlayError> {
        validate_layout(&self.changes, entries)
    }

    pub(super) fn verify(
        &self,
        upper: &Path,
        changes: &[ChangeEntry],
        entries: &[super::UpperEntry],
    ) -> Result<(), OverlayError> {
        let links = link_groups(entries);
        for change in changes {
            if self.payloads.get(&path_digest(&change.relative_path()))
                != Some(&payload(upper, change, &links)?)
            {
                return Err(OverlayError::InvalidState(format!(
                    "sealed payload changed at {}",
                    change.path
                )));
            }
        }
        Ok(())
    }
}

// Check the complete namespace before publishing a subset. Otherwise an absent
// unselected leaf would first surface while building the next view.
fn validate_layout(
    remaining: &[ChangeEntry],
    entries: &[super::UpperEntry],
) -> Result<(), OverlayError> {
    let mut expected = remaining
        .iter()
        .map(backing_path)
        .collect::<Result<BTreeSet<_>, _>>()?;
    expected.remove(Path::new(""));
    for entry in entries {
        if !expected.remove(&entry.relative)
            && !entry.metadata.is_dir()
            && !entry
                .relative
                .file_name()
                .is_some_and(|name| name == OPAQUE_WHITEOUT || name == crate::ROOT_METADATA_NAME)
        {
            return Err(OverlayError::InvalidState(format!(
                "unsealed entry at {}",
                entry.relative.display()
            )));
        }
    }
    if let Some(path) = expected.first() {
        return Err(OverlayError::InvalidState(format!(
            "missing sealed entry at {}",
            path.display()
        )));
    }
    Ok(())
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Projection {
    nonce: String,
    previous: (u64, u64),
    inode: (u64, u64),
}

pub(super) fn identity(path: &Path) -> io::Result<(u64, u64)> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() {
        return Err(io::Error::other("invalid upper generation"));
    }
    Ok((meta.dev(), meta.ino()))
}

impl Projection {
    pub(super) fn reserve(live_path: &Path, previous: (u64, u64)) -> Result<Self, OverlayError> {
        let nonce = uuid::Uuid::new_v4().to_string();
        let next = live_path.with_file_name(format!(".pvisor-view-{nonce}"));
        fs::DirBuilder::new().mode(0o700).create(&next)?;
        let result = (|| {
            File::open(super::apply_parent(live_path)?)?.sync_all()?;
            Ok(Self {
                nonce,
                previous,
                inode: identity(&next)?,
            })
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&next);
        }
        result
    }

    pub(super) fn publish(
        &self,
        live_path: &Path,
        build: impl FnOnce(&Path) -> Result<(), OverlayError>,
        #[cfg(test)] phase: &str,
    ) -> Result<(), OverlayError> {
        let nonce = uuid::Uuid::parse_str(&self.nonce).map_err(io::Error::other)?;
        let next = live_path.with_file_name(format!(".pvisor-view-{nonce}"));
        let parent = File::open(super::apply_parent(live_path)?)?;
        let slot = match identity(&next) {
            Ok(id) => Some(id),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let previous = self.previous;
        let live = identity(live_path)?;
        if live == previous && slot == Some(self.inode) {
            // A killed builder leaves only this ledger-owned directory incomplete.
            for entry in fs::read_dir(&next)? {
                super::remove_path(&entry?.path())?;
            }
            build(&next)?;
            #[cfg(test)]
            super::crash_process::interrupt(&format!("{phase}-ready"));
            crate::sys::exchange_leaf(&parent, &next, &parent, live_path)?;
            #[cfg(test)]
            super::crash_process::interrupt(&format!("{phase}-exchanged"));
        } else if live != self.inode || slot.is_some_and(|id| id != previous) {
            return Err(OverlayError::InvalidState(
                "workspace generation conflict".into(),
            ));
        }
        parent.sync_all()?;
        if slot.is_some() {
            if identity(&next)? != previous || identity(live_path)? != self.inode {
                return Err(OverlayError::InvalidState(
                    "workspace changed during exchange".into(),
                ));
            }
            fs::remove_dir_all(next)?;
            parent.sync_all()?;
        }
        Ok(())
    }
}

// The destination owns directory metadata. Only exclusive resume can reuse leaf inodes.
fn project(
    source: &Path,
    destination: &Path,
    remaining: &[ChangeEntry],
    mut leaf: impl FnMut(&Path, &Path) -> Result<(), OverlayError>,
) -> Result<(), OverlayError> {
    let mut directories = BTreeSet::from([PathBuf::new()]);
    let mut explicit = BTreeSet::new();
    let mut leaves = BTreeSet::new();
    for change in remaining {
        let path = backing_path(change)?;
        super::OverlayCore::validate_rel(&path)?;
        directories.extend(path.ancestors().skip(1).map(Path::to_owned));
        if change.new_type == Some(ChangeEntryType::Directory) {
            directories.insert(path.clone());
            explicit.insert(path);
        } else {
            leaves.insert(path);
        }
    }

    for dir in &directories {
        identity(&source.join(dir))?;
        if !dir.as_os_str().is_empty() {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(destination.join(dir))?;
        }
        if explicit.contains(dir) {
            for marker in [OPAQUE_WHITEOUT, crate::ROOT_METADATA_NAME] {
                let path = dir.join(marker);
                if source.join(&path).try_exists()? {
                    leaves.insert(path);
                }
            }
        }
    }
    for path in leaves {
        leaf(&source.join(&path), &destination.join(path))?;
        #[cfg(test)]
        super::crash_process::interrupt("view-building");
    }
    for path in directories.into_iter().rev() {
        let out = destination.join(&path);
        let dir = File::open(&out)?;
        copy_snapshot_metadata(&source.join(&path), &out)?;
        if !explicit.contains(&path) {
            super::clear_opaque_xattrs(&out)?;
        }
        dir.sync_all()?;
    }
    Ok(())
}
