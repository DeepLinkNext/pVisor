//! Packed overlays inherit only from authenticated packed roots.
use super::{
    Changes, Commit, Extent, Kind, LsmStage, Revision, StageMetadata, invalid,
    namespace::Capture,
    pack::{Delta, Pack},
};
use crate::OverlayCore;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::{
    ffi::OsStr,
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

impl Delta {
    /// Inspect only the native directory, never the merged lower inventory.
    /// Return whether the upper explicitly supplies the root's attributes.
    pub(super) fn scan_directory(
        &mut self,
        core: &OverlayCore,
        path: &Path,
        pending: &mut Vec<PathBuf>,
        count: &mut usize,
    ) -> io::Result<bool> {
        let mut explicit_root = false;
        if core.is_opaque(path) {
            self.cuts.insert(path.as_os_str().as_bytes().to_vec());
        }
        for child in fs::read_dir(core.upper_path(path))? {
            let child = child?;
            let component = child.file_name();
            if let Some(hidden) = component
                .as_bytes()
                .strip_prefix(crate::WHITEOUT_PREFIX.as_bytes())
            {
                if !child.file_type()?.is_file() {
                    return Err(invalid("invalid upper control marker"));
                }
                if component == crate::OPAQUE_NAME {
                    self.cuts.insert(path.as_os_str().as_bytes().to_vec());
                    continue;
                }
                if path.as_os_str().is_empty() && component == crate::ROOT_METADATA_NAME {
                    explicit_root = true;
                    continue;
                }
                let hidden = OsStr::from_bytes(hidden);
                OverlayCore::validate_name(hidden)?;
                let target = path.join(hidden);
                if core
                    .metadata_for_backing_lookup_optional(&target)?
                    .is_some()
                {
                    return Err(invalid("upper entry conflicts with whiteout"));
                }
                self.cuts.insert(super::key(&target)?.to_vec());
                *count += 1;
            } else {
                pending.push(OverlayCore::child(path, &component)?);
            }
            if pending.len() + *count > super::MAX_EDITS {
                return Err(invalid("too many delta entries"));
            }
        }
        Ok(explicit_root)
    }
}

/// Complete upper entry from an authorized, validated filesystem transaction.
pub struct UpperEntry<'a> {
    /// Canonical path, with the empty path reserved for the root.
    pub path: &'a Path,
    /// None for a whiteout. The producer supplies logical, not host, ownership.
    pub metadata: Option<StageMetadata>,
    /// Dense regular file bytes. Empty for all other types.
    pub data: &'a [u8],
    /// Hide inherited children of this directory.
    pub opaque: bool,
}

impl LsmStage {
    /// Publish one complete in-memory upper over an exact packed base. Every
    /// parent including the root must be supplied. `previous` is the last
    /// published upper over this base, or the base itself on first sync.
    /// Matching file data can be reused; absence always inherits from `base`,
    /// not `previous`. Requires exclusive ownership and authorization for both
    /// revisions. Keep the returned receipt; reopen after uncertain publication.
    pub fn publish_upper<'a>(
        &mut self,
        base: Revision,
        previous: Revision,
        entries: impl IntoIterator<Item = UpperEntry<'a>>,
    ) -> io::Result<Revision> {
        self.publish_upper_reusing(base, previous, entries.into_iter().map(|e| (e, None)))
    }

    /// Like `publish_upper`, but a source path replaces inline bytes with a
    /// dense regular extent from the previous upper itself, never its lower.
    /// Supply empty data and matching size for such entries. The caller must
    /// authorize both revisions and keep the store immutable under the writer
    /// lease: reuse copies the authenticated digest without rereading payload.
    /// Save the receipt durably; reopen after uncertain publication.
    pub fn publish_upper_reusing<'a>(
        &mut self,
        base: Revision,
        previous: Revision,
        entries: impl IntoIterator<Item = (UpperEntry<'a>, Option<&'a Path>)>,
    ) -> io::Result<Revision> {
        self.require_pack(base)?;
        self.require_pack(previous)?;
        if previous != base && self.index.pack(previous.number)?.base != Some(base) {
            return Err(invalid("upper belongs to another base"));
        }
        let view = self.view(previous)?;
        let prior = self.index.pack(previous.number)?.clone();
        let mut retained = prior.retention_map();
        let start = self.storage.end()?;
        let mut payload = Vec::new();
        let mut delta = Delta::default();
        let mut aliases = BTreeMap::<[u8; 32], Extent>::new();
        let mut names = std::collections::BTreeSet::new();
        for (item, source) in entries {
            let name = super::namespace::lookup_key(item.path)?;
            if names.len() >= super::MAX_EDITS || !names.insert(item.path) {
                return Err(invalid("duplicate or excessive upper entries"));
            }
            let Some(mut meta) = item.metadata else {
                if name.is_empty() || !item.data.is_empty() || item.opaque || source.is_some() {
                    return Err(invalid("invalid upper whiteout"));
                }
                delta.cuts.insert(name.to_vec());
                continue;
            };
            if meta.data_runs.is_some() || (!meta.is_dir() && (name.is_empty() || item.opaque)) {
                return Err(invalid("invalid upper type"));
            }
            let reused = if let Some(path) = source {
                if previous == base || !item.data.is_empty() || meta.mode & 0o170000 != 0o100000 {
                    return Err(invalid("invalid upper extent reference"));
                }
                let (row, old) = prior
                    .find(super::key(path)?)?
                    .ok_or_else(|| invalid("missing upper extent"))?;
                old.require_file()?;
                if !old.metadata.as_ref().is_some_and(|m| m.data_runs.is_none()) {
                    return Err(invalid("expected dense upper extent"));
                }
                // Only unchanged single-link leaves have an independent cut.
                // Rebuild alias groups together under this publication's identity.
                if !retained.is_empty()
                    && path == item.path
                    && meta.link_group.is_none()
                    && old.metadata.as_deref() == Some(&meta)
                {
                    meta.validate(old.length)?;
                    retained[row / 8] |= 1 << (row % 8);
                    continue;
                }
                Some(old)
            } else {
                None
            };
            let length = reused
                .as_ref()
                .map_or(item.data.len() as u64, |old| old.length);
            meta.validate(length)?;
            if item.opaque || !meta.is_dir() {
                delta.cuts.insert(name.to_vec());
            }
            if let Some(group) = &mut meta.link_group {
                *group = Sha256::new()
                    .chain_update(self.latest().digest)
                    .chain_update(*group)
                    .finalize()
                    .into();
            }
            let digest = reused
                .as_ref()
                .map_or_else(|| Sha256::digest(item.data).into(), |old| old.digest);
            let extent = if let Some(existing) = meta.link_group.and_then(|id| aliases.get(&id)) {
                if existing.metadata.as_deref() != Some(&meta) || existing.digest != digest {
                    return Err(invalid("inconsistent upper aliases"));
                }
                existing.clone()
            } else {
                let offset = if let Some(old) = reused {
                    old.offset
                } else if let Some(old) = self
                    .index
                    .get(name, &view)?
                    .filter(|e| e.digest == digest && e.length == length)
                {
                    if !item.data.is_empty() {
                        self.storage.read(&old)?;
                    }
                    old.offset
                } else {
                    if item.data.len() > super::MAX_BYTES - payload.len() {
                        return Err(invalid("upper payload exceeds budget"));
                    }
                    let offset = start
                        .checked_add(payload.len() as u64)
                        .ok_or_else(|| invalid("upper offset overflow"))?;
                    payload.extend_from_slice(item.data);
                    offset
                };
                let group = meta.link_group;
                let extent = Extent {
                    offset,
                    length,
                    digest,
                    metadata: Some(meta.into()),
                };
                if let Some(group) = group {
                    aliases.insert(group, extent.clone());
                }
                extent
            };
            delta.entries.insert(name.to_vec(), extent);
        }
        if !names.contains(Path::new("")) {
            return Err(invalid("missing upper root"));
        }
        for path in names {
            if let Some(parent) = path.parent()
                && !delta
                    .entries
                    .get(parent.as_os_str().as_bytes())
                    .is_some_and(Extent::directory)
            {
                return Err(invalid("missing upper parent"));
            }
        }
        delta.prune();
        let patch = retained
            .iter()
            .any(|&b| b != 0)
            .then_some((prior.as_ref(), retained.as_slice()));
        self.publish_layer(base, None, delta, &payload, patch)
    }

    /// Resolve the shared original project of a packed workspace. Full roots
    /// are their own baseline. Reject foreign or non-packed receipts.
    pub fn project_origin(&self, mut root: Revision) -> io::Result<Revision> {
        self.require_pack(root)?;
        while let Some(base) = self.index.pack(root.number)?.base {
            root = base;
        }
        Ok(root)
    }

    pub(super) fn require_pack(&self, base: Revision) -> io::Result<()> {
        if !matches!(
            self.published(base)?.commit.kind,
            Kind::Pack(_) | Kind::Delta(_)
        ) {
            return Err(invalid("delta requires a packed root"));
        }
        Ok(())
    }

    /// Publish the quiesced native upper as a new writable branch over `base`.
    /// The caller authorizes the entire pinned pack and upper, and must ensure
    /// that this upper represents changes against that exact base. No lower
    /// inventory is imported. Whiteouts and opaque directories mask subtrees.
    /// Keep backing stable and outside the store, as for `capture_tree`.
    pub fn capture_delta(&mut self, base: Revision, core: &OverlayCore) -> io::Result<Revision> {
        self.require_pack(base)?;
        for root in core.capture_roots() {
            self.storage.check_capture_root(root)?;
        }
        self.capture_native(base, core, Capture::Delta)
    }

    /// Collapse a nonempty chain of delta packs `(base, tip]` over the same
    /// pinned base. Neither the base inventory nor inherited payloads are read.
    /// Rejects intervening mutable edits, forks and full snapshots. Original
    /// receipts remain valid. Reopen after uncertain publication as for commit.
    pub fn compact_delta(&mut self, base: Revision, tip: Revision) -> io::Result<Revision> {
        let delta = self.merge_delta(base, tip)?;
        for value in delta.entries.values() {
            self.storage.read(value)?;
        }
        self.publish_delta(base, Some(tip), delta, &[])
    }

    /// Copy a packed project baseline and the selected upper into an independent
    /// store. Returns the new (project, execution) roots. Both endpoints must be
    /// authorized and held under the source lease. The destination must be a
    /// private, empty directory outside the store; discard it on failure.
    pub fn export_workspace(
        &self,
        origin: Revision,
        selected: Revision,
        destination: &Path,
    ) -> io::Result<(Revision, Revision)> {
        let (base, copies) = self.export_workspace_views(origin, &[selected], destination)?;
        Ok((base, copies[0]))
    }

    /// Copy only the authorized views and their shared project baseline to a
    /// private empty destination. Returns the new baseline and roots in input
    /// order. Keep source files stable; discard the destination on failure.
    pub fn export_workspace_views(
        &self,
        origin: Revision,
        selected: &[Revision],
        destination: &Path,
    ) -> io::Result<(Revision, Vec<Revision>)> {
        self.require_pack(origin)?;
        let mut child = self.export(origin, destination)?;
        let base = child.compact_range(child.revision(0)?, child.head())?;
        let mut copies = Vec::with_capacity(selected.len());
        for &view in selected {
            if view == origin {
                copies.push(base);
                continue;
            }
            let mut delta = self.merge_delta(origin, view)?;
            child
                .storage
                .copy_live(&self.storage, delta.entries.values_mut())?;
            copies.push(child.publish_delta(base, None, delta, &[])?);
        }
        Ok((base, copies))
    }

    fn merge_delta(&self, base: Revision, mut tip: Revision) -> io::Result<Delta> {
        self.require_pack(base)?;
        self.check_range(base, tip)?;
        let mut layers = Vec::new();
        while tip != base {
            if !matches!(self.published(tip)?.commit.kind, Kind::Delta(_)) {
                return Err(invalid("expected consecutive packed deltas"));
            }
            let layer = self.index.pack(tip.number)?;
            layers.push(layer);
            tip = layer.base.ok_or_else(|| invalid("missing delta base"))?;
        }
        let mut merged = Delta::default();
        for layer in layers.into_iter().rev() {
            layer.merge(&mut merged)?;
        }
        merged.prune();
        Ok(merged)
    }

    pub(super) fn verify_delta(
        &self,
        commit: &Commit,
        pack: &Pack,
        verified: &mut std::collections::BTreeSet<(u64, u64, [u8; 32])>,
    ) -> io::Result<()> {
        let base = self.revision(commit.parent)?;
        if pack.base != Some(base) {
            return Err(invalid("delta pack base mismatch"));
        }
        let mut delta = Delta::default();
        pack.merge(&mut delta)?;
        if let Some(tip) = commit.source
            && self.merge_delta(base, tip)? != delta
        {
            return Err(invalid("delta differs from source"));
        }
        for extent in delta.entries.values() {
            // Only reuse payload verification within this exclusive open. Each
            // row's metadata was independently validated by Extent::decode.
            let key = (extent.offset, extent.length, extent.digest);
            if !verified.contains(&key) {
                self.storage.read(extent)?;
                if verified.len() == super::MAX_EDITS {
                    verified.clear();
                }
                verified.insert(key);
            }
        }
        Ok(())
    }

    pub(super) fn publish_delta(
        &mut self,
        base: Revision,
        source: Option<Revision>,
        delta: Delta,
        bytes: &[u8],
    ) -> io::Result<Revision> {
        self.publish_layer(base, source, delta, bytes, None)
    }

    fn publish_layer(
        &mut self,
        base: Revision,
        source: Option<Revision>,
        delta: Delta,
        bytes: &[u8],
        patch: Option<(&Pack, &[u8])>,
    ) -> io::Result<Revision> {
        if self.poisoned {
            return Err(invalid("stage writer needs reopen"));
        }
        let (digest, pack) = self.storage.publish_delta(base, &delta, bytes, patch)?;
        let root = self.publish(
            Changes::new(),
            &[],
            Commit::new(base, Kind::Delta(digest), source)?,
        )?;
        self.index.attach(root.number, pack);
        Ok(root)
    }
}
