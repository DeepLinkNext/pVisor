//! No-follow metadata from an explicitly authorized, quiescent native view.
use super::pack::Delta;
use super::{
    Changes, Commit, Extent, Kind, LsmStage, MAX_BYTES, MAX_EDITS, Revision, invalid, key,
};
use crate::{OverlayCore, ResolvedMetadata, backend, logical_identity, sys};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs, io,
    os::unix::{
        ffi::OsStrExt,
        fs::{FileExt, MetadataExt},
    },
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) const MAX_VALUE: usize = 1 << 20;

pub(super) enum Capture<'a> {
    Tree,
    Proposal(&'a [PathBuf]),
    Delta,
}

/// Logical Unix attributes of a captured name. These describe the snapshot;
/// they never grant permissions or request a host ownership change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageMetadata {
    /// Unix mode including the type bits.
    pub mode: u32,
    /// Logical owner, accounting for the overlay's identity override.
    pub uid: u32,
    /// Logical group.
    pub gid: u32,
    /// File length or symlink target byte count; zero for directories.
    pub size: u64,
    /// Allocated 512-byte blocks observed on the source.
    pub blocks: u64,
    /// Logical `(offset, length)` data runs in payload order. Gaps are zero.
    /// `None` means dense data; an empty list describes an all-hole file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_runs: Option<Vec<(u64, u64)>>,
    /// Last modification time, seconds since the Unix epoch.
    pub mtime: i64,
    /// Subsecond part of `mtime`, less than one billion.
    pub nanos: u32,
    /// Raw target bytes. Never resolved during capture.
    pub target: Option<Vec<u8>>,
    /// Opaque alias identity for multiply linked regular files.
    pub link_group: Option<[u8; 32]>,
    /// Sorted no-follow extended attributes, excluding overlay internals.
    pub xattrs: Vec<(Vec<u8>, Vec<u8>)>,
}

pub(super) fn lookup_key(path: &Path) -> io::Result<&[u8]> {
    if path.as_os_str().is_empty() {
        Ok(b"")
    } else {
        key(path)
    }
}

impl StageMetadata {
    /// Whether this entry is an explicit directory, including the root.
    pub fn is_dir(&self) -> bool {
        self.mode & 0o170000 == 0o040000
    }

    pub(super) fn validate(&self, length: u64) -> io::Result<()> {
        if self.size > MAX_BYTES as u64 {
            return Err(invalid("stage inode exceeds logical size limit"));
        }
        let mut stored = self.size;
        if let Some(runs) = &self.data_runs {
            if self.mode & 0o170000 != 0o100000 {
                return Err(invalid("sparse non-file entry"));
            }
            let mut end = 0;
            stored = 0;
            for &(offset, len) in runs {
                if offset < end || len == 0 || offset > self.size || len > self.size - offset {
                    return Err(invalid("invalid sparse file range"));
                }
                end = offset + len;
                stored += len;
            }
        }
        let valid = match self.mode & 0o170000 {
            0o100000 => self.target.is_none() && stored == length,
            0o010000 | 0o140000 => {
                self.mode & 0o7000 == 0
                    && self.size == 0
                    && self.blocks == 0
                    && length == 0
                    && self.target.is_none()
                    && self.link_group.is_none()
                    && self.xattrs.is_empty()
            }
            0o040000 => {
                self.target.is_none() && self.size == 0 && length == 0 && self.link_group.is_none()
            }
            0o120000 => {
                self.link_group.is_none()
                    && length == 0
                    && self.target.as_ref().is_some_and(|t| {
                        !t.is_empty() && !t.contains(&0) && t.len() as u64 == self.size
                    })
            }
            _ => false,
        };
        if !valid
            || self.nanos >= 1_000_000_000
            || self.mode & !0o177777 != 0
            || self.xattrs.windows(2).any(|w| w[0].0 >= w[1].0)
            || self.xattrs.iter().any(|(name, _)| !visible_xattr(name))
        {
            return Err(invalid("inconsistent stage inode metadata"));
        }
        Ok(())
    }

    fn inspect(entry: &ResolvedMetadata) -> io::Result<Self> {
        let path = &entry.resolved.path;
        let meta = &entry.metadata;
        if backend::attributes(path)?.is_some()
            || !(meta.is_file() || meta.is_symlink() || meta.is_dir())
        {
            return Err(io::Error::from(io::ErrorKind::Unsupported));
        }
        let id = logical_identity(path, meta)?;
        if id.mode & 0o170000 != meta.mode() & 0o170000 {
            return Err(invalid("stage inode type mismatch"));
        }
        let mut xattrs = Vec::new();
        let mut remaining = MAX_VALUE;
        for name in sys::list_xattrs(path)? {
            if visible_xattr(&name) {
                let value = sys::get_xattr(path, OsStr::from_bytes(&name))?;
                remaining = remaining
                    .checked_sub(name.len() + value.len())
                    .ok_or_else(|| invalid("stage xattr budget exceeded"))?;
                xattrs.push((name, value));
            }
        }
        xattrs.sort_unstable();
        let target = if meta.is_symlink() {
            Some(fs::read_link(path)?.as_os_str().as_bytes().to_vec())
        } else {
            None
        };
        let link_group = (meta.is_file() && meta.nlink() > 1).then(|| {
            Sha256::new()
                .chain_update(meta.dev().to_le_bytes())
                .chain_update(meta.ino().to_le_bytes())
                .finalize()
                .into()
        });
        let metadata = Self {
            uid: id.uid,
            gid: id.gid,
            mode: id.mode,
            blocks: meta.blocks(),
            data_runs: None,
            size: if meta.is_dir() { 0 } else { meta.len() },
            mtime: meta.mtime(),
            nanos: meta.mtime_nsec().try_into().map_err(io::Error::other)?,
            link_group,
            target,
            xattrs,
        };
        metadata.validate(if meta.is_file() { meta.len() } else { 0 })?;
        Ok(metadata)
    }
}

// A filesystem can conservatively report dense data. Never infer holes
// from the contents of written buffers.
fn data_runs(file: &fs::File, size: u64) -> io::Result<Option<Vec<(u64, u64)>>> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if size != 0 {
        let mut runs = Vec::new();
        let mut cursor = 0;
        while cursor < size {
            let start = match sys::seek(file, cursor as i64, libc::SEEK_DATA) {
                Ok(start) => start as u64,
                Err(e) if e.raw_os_error() == Some(libc::ENXIO) => break,
                Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOTSUP)) => {
                    return Ok(None);
                }
                Err(e) => return Err(e),
            };
            let end = sys::seek(file, start as i64, libc::SEEK_HOLE)? as u64;
            if start < cursor || end <= start || end > size || runs.len() >= MAX_EDITS {
                return Err(invalid("invalid or fragmented sparse file"));
            }
            if start == 0 && end == size {
                return Ok(None);
            }
            runs.push((start, end - start));
            cursor = end;
        }
        return Ok(Some(runs));
    }
    Ok(None)
}

fn read_native(entry: &ResolvedMetadata, metadata: &mut StageMetadata) -> io::Result<Vec<u8>> {
    let file = super::super::open(&entry.resolved.path, false)?;
    let actual = file.metadata()?;
    if !actual.is_file()
        || actual.len() != metadata.size
        || (actual.dev(), actual.ino()) != (entry.metadata.dev(), entry.metadata.ino())
    {
        return Err(invalid("stage file rebound during capture"));
    }
    metadata.data_runs = data_runs(&file, metadata.size)?;
    let mut data = Vec::new();
    let dense = [(0, metadata.size)];
    for &(offset, length) in metadata.data_runs.as_deref().unwrap_or(&dense) {
        let start = data.len();
        data.resize(start + length as usize, 0);
        file.read_exact_at(&mut data[start..], offset)?;
    }
    metadata.validate(data.len() as u64)?;
    Ok(data)
}

fn visible_xattr(name: &[u8]) -> bool {
    let attr = OsStr::from_bytes(name);
    !name.is_empty()
        && !name.contains(&0)
        && !crate::is_private_metadata_xattr(attr)
        && !crate::core::OPAQUE_XATTRS
            .iter()
            .any(|s| attr == OsStr::new(s))
        && !crate::is_stored_overlay_xattr(attr)
}

impl LsmStage {
    /// Query no-follow attributes at a retained revision. Use `""` for the
    /// captured root. Plain `Put` values and absent names have no metadata.
    pub fn metadata(&self, revision: Revision, path: &Path) -> io::Result<Option<StageMetadata>> {
        Ok(self
            .index
            .get(lookup_key(path)?, &self.view(revision)?)?
            .and_then(|e| e.metadata.map(|m| (*m).clone())))
    }

    /// Replace the main view with all visible names from a quiesced native
    /// overlay. The caller must authorize the entire tree (including lowers)
    /// and keep the store outside it. Records observations through OverlayCore.
    /// Rejects special files, remote backends, pending image deltas and batches
    /// beyond the normal entry, payload and redo limits. Does not follow links.
    pub fn capture_tree(&mut self, core: &OverlayCore) -> io::Result<Revision> {
        for root in core.capture_roots() {
            self.storage.check_capture_root(root)?;
        }
        self.capture_native(self.head(), core, Capture::Tree)
    }

    pub(super) fn capture_native(
        &mut self,
        expected: Revision,
        core: &OverlayCore,
        capture: Capture<'_>,
    ) -> io::Result<Revision> {
        if core.delta.is_some() {
            return Err(io::Error::from(io::ErrorKind::Unsupported));
        }
        let upper = match capture {
            Capture::Proposal(paths) => Some(paths),
            _ => None,
        };
        let incremental = matches!(capture, Capture::Delta);
        if (!incremental && self.branch_head(expected)? != expected)
            || upper.is_some_and(|paths| paths.len() > MAX_EDITS)
        {
            return Err(invalid("invalid capture head or size"));
        }
        let mut pending = upper.map_or_else(|| vec![PathBuf::new()], |paths| paths.to_vec());
        pending.sort_unstable();
        if pending.windows(2).any(|w| w[0] == w[1]) {
            return Err(invalid("duplicate upper capture path"));
        }
        let view = self.view(expected)?;
        let mut prior = if incremental {
            BTreeMap::new()
        } else {
            self.index.entries(&view)?
        };
        let mut delta = Delta::default();
        let mut changes = Changes::new();
        let mut links: BTreeMap<[u8; 32], Extent> = BTreeMap::new();
        let mut payload = Vec::new();
        let start = self.storage.end()?;
        let mut count = 0;
        while let Some(path) = pending.pop() {
            count += 1;
            let name = if upper.is_some() {
                key(&path)?
            } else {
                lookup_key(&path)?
            };
            let entry = if upper.is_some() {
                core.prepare_file_read(&path)?
            } else {
                core.observe_read_resolved(&path)?
            };
            if upper.is_some() && (!entry.resolved.is_upper || !entry.metadata.is_file()) {
                return Err(invalid("missing regular upper file"));
            }
            if incremental && !entry.resolved.is_upper {
                return Err(invalid("delta path missing from upper"));
            }
            let mut metadata = StageMetadata::inspect(&entry)?;
            if incremental && metadata.is_dir() {
                let explicit_root = delta.scan_directory(core, &path, &mut pending, &mut count)?;
                if name.is_empty() && !explicit_root {
                    if delta.cuts.contains(name)
                        && let Some(root) = self.index.get(name, &view)?
                    {
                        delta.entries.insert(Vec::new(), root);
                    }
                    continue;
                }
            } else if metadata.is_dir() {
                for (child, _) in core.directory_candidates(&path)? {
                    if pending.len() + count >= MAX_EDITS {
                        return Err(invalid("too many stage entries"));
                    }
                    pending.push(path.join(child));
                }
            }
            let old = if incremental {
                self.index.get(name, &view)?
            } else {
                prior.remove(name)
            };
            if incremental {
                if !metadata.is_dir() {
                    delta.cuts.insert(name.to_vec());
                }
                // Native inode numbers can be recycled between snapshots.
                if let Some(group) = &mut metadata.link_group {
                    *group = Sha256::new()
                        .chain_update(self.latest().digest)
                        .chain_update(*group)
                        .finalize()
                        .into();
                }
            }
            let extent = if let Some(alias) = metadata.link_group.and_then(|g| links.get(&g)) {
                metadata.data_runs = alias.metadata.as_ref().and_then(|m| m.data_runs.clone());
                if alias.metadata.as_deref() != Some(&metadata) {
                    return Err(invalid("hardlink changed during capture"));
                }
                alias.clone()
            } else {
                let data = if entry.metadata.is_file() {
                    read_native(&entry, &mut metadata)?
                } else {
                    Vec::new()
                };
                let digest = Sha256::digest(&data).into();
                let offset = if let Some(previous) = old.as_ref().filter(|e| e.digest == digest) {
                    if incremental && !data.is_empty() {
                        self.storage.read(previous)?;
                    }
                    previous.offset
                } else {
                    if data.len() > MAX_BYTES - payload.len() {
                        return Err(invalid("capture exceeds 64 MiB"));
                    }
                    let offset = start
                        .checked_add(payload.len() as u64)
                        .ok_or_else(|| invalid("stage overflow"))?;
                    payload.extend_from_slice(&data);
                    offset
                };
                let group = metadata.link_group;
                let value = Extent {
                    offset,
                    length: data.len() as u64,
                    digest,
                    metadata: Some(Arc::new(metadata)),
                };
                if let Some(group) = group {
                    links.insert(group, value.clone());
                }
                value
            };
            if incremental {
                delta.entries.insert(name.to_vec(), extent);
            } else if old.as_ref() != Some(&extent) {
                changes.insert(name.to_vec(), Some(extent));
            }
        }
        if incremental {
            delta.prune();
            return self.publish_delta(expected, None, delta, &payload);
        }
        changes.extend(prior.into_keys().map(|name| (name, None)));
        if changes.len() > MAX_EDITS {
            return Err(invalid("too many stage edits"));
        }
        self.publish(changes, &payload, Commit::new(expected, Kind::Edit, None)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    #[case::fifo(0o010600)]
    #[case::socket(0o140660)]
    fn endpoints_are_metadata_only(#[case] mode: u32) -> io::Result<()> {
        let mut metadata = StageMetadata {
            mode,
            uid: 12,
            gid: 34,
            size: 0,
            blocks: 0,
            mtime: 10,
            nanos: 0,
            target: None,
            link_group: None,
            data_runs: None,
            xattrs: vec![],
        };
        metadata.validate(0)?;
        assert!(metadata.validate(1).is_err());
        let extent = Extent {
            offset: 0,
            length: 0,
            digest: Sha256::digest([]).into(),
            metadata: Some(Arc::new(metadata.clone())),
        };
        let decoded = Extent::decode(&extent.encode()?)?;
        assert_eq!(decoded, extent);
        assert_eq!(
            decoded.require_file().unwrap_err().raw_os_error(),
            Some(libc::ENXIO)
        );
        metadata.xattrs.push((b"user.attr".to_vec(), vec![]));
        assert!(metadata.validate(0).is_err());
        Ok(())
    }

    #[test]
    fn typed_extent_roundtrips_binary_xattrs_and_rejects_invalid_runs() -> io::Result<()> {
        let mut metadata = StageMetadata {
            mode: 0o100640,
            uid: 12,
            gid: 34,
            size: 4096,
            blocks: 1,
            mtime: -1,
            nanos: 999_999_999,
            target: None,
            link_group: None,
            data_runs: Some(vec![(10, 2), (4095, 1)]),
            xattrs: vec![(b"user.value".to_vec(), vec![0, 0xff])],
        };
        let extent = Extent {
            offset: 0,
            length: 3,
            digest: Sha256::digest(b"abc").into(),
            metadata: Some(Arc::new(metadata.clone())),
        };
        assert_eq!(Extent::decode(&extent.encode()?)?, extent);
        metadata.data_runs = Some(vec![(10, 2), (11, 1)]);
        assert!(metadata.validate(3).is_err());
        metadata.data_runs = Some(vec![(u64::MAX, 3)]);
        assert!(metadata.validate(3).is_err());
        metadata.data_runs = None;
        metadata.xattrs = vec![(crate::OVERRIDE_STAT_XATTR.as_bytes().to_vec(), vec![])];
        assert!(metadata.validate(4096).is_err());
        Ok(())
    }
}
