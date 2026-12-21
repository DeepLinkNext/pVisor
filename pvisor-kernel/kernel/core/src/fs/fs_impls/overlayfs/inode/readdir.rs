// SPDX-License-Identifier: MPL-2.0

//! The merged-directory snapshot builder and its enumeration service.
//!
//! A merged directory answers `readdir` from one **snapshot**: the immutable result of a single
//! bottom-up merge over the layers `lookup` already materialized. The snapshot lives in the
//! directory's transaction-lock payload, which holds `None` while no current snapshot exists;
//! a mutation that changes the visible name set clears that payload, so the next read merges
//! again. A stable lower file can supply its projected identity during the whiteout probe.
//! Other deferred identities are resolved while emitting.
//!
//! ## Cookies
//!
//! A cookie is a position: `.` is `1`, `..` is `2`, and the entry at index `i` is published with
//! cookie `3 + i`. A whiteout keeps its position without being emitted, so a seek always lands on
//! the next unconsumed entry. An entry whose identity must come from the overlay itself carries
//! inode number `0` in the snapshot and is resolved while emitting, through the same lookup that
//! `stat` uses. The two dot names are not entries here: cookies `1` and `2` are reserved for them.

use core::hash::BuildHasher;

use hashbrown::{HashTable, hash_map::DefaultHashBuilder};

use super::{OverlayInode, xattr::OverlayXattrType};
use crate::{
    fs::{
        file::InodeType,
        utils::DirentVisitor,
        vfs::{
            inode::Metadata,
            path::{Dentry, is_dot_or_dotdot},
        },
    },
    prelude::*,
};

/// One entry of a merged-directory snapshot: its index in the snapshot is its cookie.
pub(super) struct ReaddirEntry {
    name: String,
    type_: InodeType,
    layer_index: usize,
    /// The inode number to publish; `0` means the emit path must resolve it through the overlay.
    overlay_ino: u64,
    is_whiteout: bool,
}

impl ReaddirEntry {
    pub(super) fn name(&self) -> &str {
        &self.name
    }

    pub(super) fn type_(&self) -> InodeType {
        self.type_
    }

    /// Returns the inode number to publish, or `0` when the emit path must resolve it.
    pub(super) fn overlay_ino(&self) -> u64 {
        self.overlay_ino
    }

    pub(super) fn is_whiteout(&self) -> bool {
        self.is_whiteout
    }

    fn new(name: &str, type_: InodeType, layer_index: usize, overlay_ino: u64) -> Self {
        Self {
            name: String::from(name),
            type_,
            layer_index,
            overlay_ino,
            is_whiteout: false,
        }
    }
}

/// One immutable snapshot of a merged directory; its length is fixed where it is built.
pub(super) struct ReaddirCache {
    entries: Box<[ReaddirEntry]>,
}

impl ReaddirCache {
    pub(super) fn entries(&self) -> &[ReaddirEntry] {
        &self.entries
    }
}

pub(super) type OverlayInodeLockPayload = Option<Arc<ReaddirCache>>;

pub(super) type OverlayInodeLockGuard<'a> = MutexGuard<'a, OverlayInodeLockPayload>;

impl OverlayInode {
    /// Returns this directory's current readdir cache.
    ///
    /// The cache is rebuilt under the transaction lock when the slot holds none, and the rebuild
    /// is published into the slot.
    pub(super) fn current_readdir_cache(&self) -> Result<Arc<ReaddirCache>> {
        let mut slot = self.lock();
        if let Some(current) = slot.as_ref() {
            // A snapshot that is still in the slot is current: it is immutable by construction.
            return Ok(current.clone());
        }
        // The rebuild runs under the transaction lock, where every other reader of the slot runs.
        let (entries, has_origin) = self.build_merged_entries()?;
        let snapshot = Arc::new(ReaddirCache {
            entries: entries.into_boxed_slice(),
        });
        *slot = Some(snapshot.clone());
        if !has_origin && let Some(upper_real) = self.upper.get() {
            // The durable marker mirrors this predicate, so it may go once the predicate is false.
            let namespace = self.fs_arc().policy().xattr_namespace();
            let _ = OverlayXattrType::Impure.remove_from(upper_real.dentry(), namespace);
        }
        Ok(snapshot)
    }

    /// Reports whether this directory's merged view holds no visible content.
    ///
    /// The caller's payload is the snapshot the answer is read from, or `None` to rebuild one:
    /// holding the transaction lock across that adoption is what makes the verdict evidence.
    pub(super) fn is_empty_dir(&self, payload: &OverlayInodeLockPayload) -> Result<bool> {
        let rebuilt;
        let entries: &[ReaddirEntry] = match payload {
            Some(snapshot) => snapshot.entries(),
            None => {
                rebuilt = self.build_merged_entries()?.0;
                &rebuilt
            }
        };
        Ok(!entries.iter().any(|entry| !entry.is_whiteout))
    }

    /// Returns the merged entries and whether the directory must keep its impure marker.
    fn build_merged_entries(&self) -> Result<(Vec<ReaddirEntry>, bool)> {
        let fs = self.fs_arc();
        let namespace = fs.policy().xattr_namespace();
        // Without pass-through identity every published number may differ from the layer's own.
        let defer_all = !fs.identity().is_same_fs_passthrough();
        // The impure marker is the durable mirror of "an entry took its identity from a lower".
        let dir_is_impure = match self.upper.get() {
            Some(upper) => OverlayXattrType::Impure.is_positive_on(upper.dentry(), namespace)?,
            None => false,
        };

        let mut entries: Vec<ReaddirEntry> = Vec::new();
        let mut index = HashTable::new();
        let hasher = DefaultHashBuilder::default();
        // Bottom-up: the lowers run lowest first, and the upper folds in last so that it wins.
        let layers = self.lowers.iter().rev().chain(self.upper.get());
        for layer in layers {
            let layer_index = layer.layer_index();
            let dir = layer.dentry().as_dir_dentry_or_err()?;
            dir.inode().read_all_dirents(&mut LayerEntryVisitor {
                layer_index,
                defer_ino: defer_all || (layer_index == 0 && dir_is_impure),
                entries: &mut entries,
                index: &mut index,
                hasher: &hasher,
            })?;
        }
        drop(index);
        self.resolve_entry_whiteouts(&mut entries)?;
        let has_origin = dir_is_impure && self.has_preserved_origin(&entries)?;
        Ok((entries, has_origin))
    }

    /// Probes each position's winner for whiteout form, so emit can suppress it in place.
    fn resolve_entry_whiteouts(&self, entries: &mut [ReaddirEntry]) -> Result<()> {
        let fs = self.fs_arc();
        let stable_lower = matches!(self.lowers.as_slice(), [lower]
            if lower.real_inode().fs().has_stable_namespace());
        for entry in entries {
            // Only these two forms can carry a whiteout here, so every other type skips the probe.
            if !matches!(entry.type_, InodeType::CharDevice | InodeType::File) {
                continue;
            }
            let layer_dir = self.layer_dir(entry.layer_index)?;
            let stable_file =
                stable_lower && entry.layer_index != 0 && entry.type_ == InodeType::File;
            // A nonempty immutable file cannot be a whiteout.
            let ino = if stable_file
                && let Some(metadata) = layer_dir.inode().immutable_child_metadata(&entry.name)?
                && can_project_file(&metadata)
            {
                metadata.ino
            } else {
                let (child, observed) = match layer_dir
                    .as_dir_dentry_or_err()?
                    .lookup_child_observed(&entry.name, None)
                {
                    Ok(child) => child,
                    // A name the layer no longer holds is no whiteout; the merge owns that verdict.
                    Err(err) if err.error() == Errno::ENOENT => continue,
                    Err(err) => return Err(err),
                };
                if entry.layer_index == 0 || !stable_lower {
                    entry.is_whiteout = fs.is_whiteout(&child)?;
                    continue;
                }
                let metadata = match observed {
                    Some(metadata) => metadata,
                    None => child.inode().metadata()?,
                };
                entry.is_whiteout = fs.is_whiteout_with_metadata(&child, &metadata)?;
                if !stable_file || !can_project_file(&metadata) {
                    continue;
                }
                child.inode().ino()
            };
            if entry.overlay_ino == 0 {
                let id = fs.identity().layer_id(entry.layer_index, ino);
                entry.overlay_ino = fs.identity().project(id, false).ino;
            }
        }
        Ok(())
    }

    fn has_preserved_origin(&self, entries: &[ReaddirEntry]) -> Result<bool> {
        let fs = self.fs_arc();
        // Probe every winner so an earlier match cannot hide a later lookup error.
        let mut found = false;
        for entry in entries {
            if entry.layer_index != 0 {
                // A lower winner is its own identity source, so it is origin-preserved already.
                found = true;
                continue;
            }
            let layer_dir = self.layer_dir(entry.layer_index)?;
            let child = match layer_dir.as_dir_dentry_or_err()?.lookup_child(&entry.name) {
                Ok(child) => child,
                // A name that is already gone carries no record, so it is not origin-preserved.
                Err(err) if err.error() == Errno::ENOENT => continue,
                Err(err) => return Err(err),
            };
            found |= fs.origin_of(&child).is_some();
        }
        Ok(found)
    }

    fn layer_dir(&self, layer_index: usize) -> Result<&Arc<Dentry>> {
        let layer_dentry = if layer_index == 0 {
            self.upper.get().map(|upper| upper.dentry())
        } else {
            // A mount-level index is not a stack position: only the materialized lowers are here.
            self.lowers
                .iter()
                .find(|layer| layer.layer_index() == layer_index)
                .map(|lower| lower.dentry())
        };
        layer_dentry.ok_or_else(|| {
            Error::with_message(
                Errno::EIO,
                "the merged entry names a layer this directory does not have",
            )
        })
    }
}

fn can_project_file(metadata: &Metadata) -> bool {
    metadata.type_ == InodeType::File && metadata.size != 0 && metadata.nr_hard_links == 1
}

/// The index stores positions, not a second copy of each name.
struct LayerEntryVisitor<'a> {
    layer_index: usize,
    defer_ino: bool,
    entries: &'a mut Vec<ReaddirEntry>,
    index: &'a mut HashTable<usize>,
    hasher: &'a DefaultHashBuilder,
}

impl DirentVisitor for LayerEntryVisitor<'_> {
    fn visit(&mut self, name: &str, ino: u64, type_: InodeType, _offset: usize) -> Result<()> {
        if is_dot_or_dotdot(name) {
            return Ok(());
        }
        let ino = if self.defer_ino { 0 } else { ino };
        let hash = self.hasher.hash_one(name);
        let entries = &mut *self.entries;
        if let Some(&position) = self.index.find(hash, |&i| entries[i].name() == name) {
            // A higher layer replaces the winner without changing its cookie.
            let entry = &mut entries[position];
            entry.type_ = type_;
            entry.layer_index = self.layer_index;
            entry.overlay_ino = ino;
        } else {
            let position = entries.len();
            entries.push(ReaddirEntry::new(name, type_, self.layer_index, ino));
            self.index
                .insert_unique(hash, position, |&i| self.hasher.hash_one(entries[i].name()));
        }
        Ok(())
    }
}
