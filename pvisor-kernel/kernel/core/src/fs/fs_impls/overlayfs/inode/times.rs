// SPDX-License-Identifier: MPL-2.0

//! Timestamp-only copies for single-link regular files on a pinned WAL lower.
//! Keep the lower data until a promotion or an explicit durability boundary.

use core::{sync::atomic::Ordering, time::Duration};

use super::{OverlayInode, copyup::CopyUp};
use crate::{
    fs::{
        fs_impls::{copy_stats, overlayfs::fs::OverlayFs},
        vfs::{inode::Inode, path::Dentry},
    },
    prelude::*,
};

#[derive(Clone, Copy, Debug)]
pub(super) struct Times {
    pub(super) atime: Duration,
    pub(super) mtime: Duration,
    pub(super) ctime: Duration,
}

#[derive(Debug)]
struct PendingFile {
    dentry: Arc<Dentry>,
    bytes: usize,
}

#[derive(Debug, Default)]
struct PendingTimes {
    // A pinned dentry keeps its inode address unique until removal.
    entries: BTreeMap<usize, PendingFile>,
    bytes: usize,
}

#[derive(Debug)]
pub(in crate::fs::fs_impls::overlayfs) struct DirtyTimes {
    pending: Mutex<PendingTimes>,
}

impl DirtyTimes {
    pub(in crate::fs::fs_impls::overlayfs) fn new() -> Self {
        Self {
            pending: Mutex::new(PendingTimes::default()),
        }
    }

    fn pin(&self, inode: &OverlayInode, dentry: &Dentry, bytes: usize) -> bool {
        // Bound both the retained dentries and the data a later root sync
        // would have to copy. Larger promotions stay interruptible by the caller.
        const MAX_ENTRIES: usize = 4096;
        const MAX_DEFERRED_BYTES: usize = 32 << 20;
        let mut pending = self.pending.lock();
        if pending.entries.len() >= MAX_ENTRIES || bytes > MAX_DEFERRED_BYTES - pending.bytes {
            return false;
        }
        // The inode transaction lock serializes first admission with retirement.
        pending.entries.insert(
            inode.key_for_times(),
            PendingFile {
                dentry: dentry.this(),
                bytes,
            },
        );
        pending.bytes += bytes;
        true
    }

    fn unpin(&self, inode: &OverlayInode) {
        let mut pending = self.pending.lock();
        if let Some(file) = pending.entries.remove(&inode.key_for_times()) {
            pending.bytes -= file.bytes;
        }
    }

    pub(in crate::fs::fs_impls::overlayfs) fn flush(&self, fs: &OverlayFs) -> Result<()> {
        // Never acquire a directory or inode transaction lock under the index lock.
        let snapshot = {
            let pending = self.pending.lock();
            let mut snapshot = Vec::new();
            snapshot
                .try_reserve_exact(pending.entries.len())
                .map_err(|_| Error::new(Errno::ENOMEM))?;
            snapshot.extend(pending.entries.values().map(|file| file.dentry.clone()));
            snapshot
        };
        for dentry in snapshot {
            let inode = dentry.inode().downcast_ref::<OverlayInode>().unwrap();
            inode.flush_times_at(fs, &dentry, CopyUp::TimestampWriteback)?;
        }
        Ok(())
    }
}

impl OverlayInode {
    fn key_for_times(&self) -> usize {
        self as *const Self as usize
    }

    pub(super) fn private_times(&self) -> Option<Times> {
        let times = self.times.get()?;
        if self.upper.get().is_some() {
            return None;
        }
        Some(*times.lock())
    }

    pub(super) fn try_set_times(
        &self,
        dentry: &Dentry,
        atime: Option<Duration>,
        mtime: Option<Duration>,
        ctime: Duration,
    ) -> Result<bool> {
        if self.upper.get().is_some() || !self.type_().is_regular_file() {
            return Ok(false);
        }
        let fs = self.fs_arc();
        if !fs.has_wal_upper() || fs.policy().is_effective_read_only() {
            return Ok(false);
        }
        let _guard = self.lock();
        if self.upper.get().is_some() {
            return Ok(false);
        }
        let slot = if let Some(slot) = self.times.get() {
            slot
        } else {
            let lower = self.real_object().real_inode();
            if !lower.fs().has_stable_namespace() {
                return Ok(false);
            }
            let attrs = lower.metadata()?;
            // An open, unlinked inode has no name to publish or charge.
            if attrs.nr_hard_links != 1
                || (!self.is_name_taken() && !fs.dirty_times.pin(self, dentry, attrs.size))
            {
                return Ok(false);
            }
            self.times.call_once(|| {
                Box::new(SpinLock::new(Times {
                    atime: attrs.last_access_at,
                    mtime: attrs.last_modify_at,
                    ctime: attrs.last_meta_change_at,
                }))
            })
        };
        let mut times = slot.lock();
        times.atime = atime.unwrap_or(times.atime);
        times.mtime = mtime.unwrap_or(times.mtime);
        times.ctime = ctime;
        copy_stats::METADATA.fetch_add(1, Ordering::Relaxed);
        Ok(true)
    }

    // Called under the inode transaction lock after publication or unlink.
    pub(super) fn unpin_times(&self) {
        if self.times.get().is_some() {
            self.fs_arc().dirty_times.unpin(self);
        }
    }

    fn flush_times_at(&self, fs: &OverlayFs, dentry: &Dentry, cause: CopyUp) -> Result<()> {
        // A concurrent promotion or unlink can retire a snapshot entry. Do
        // not carry the child lock into the parent-first promotion path.
        let retired = || {
            let _guard = self.lock();
            self.upper.get().is_some() || self.is_name_taken()
        };
        if retired() {
            return Ok(());
        }
        match fs.promote_chain(dentry, cause) {
            Err(_) if retired() => Ok(()),
            result => result,
        }
    }

    pub(super) fn flush_times(&self) -> Result<()> {
        if self.private_times().is_none() {
            return Ok(());
        }
        let fs = self.fs_arc();
        let entry = fs
            .dirty_times
            .pending
            .lock()
            .entries
            .get(&self.key_for_times())
            .map(|file| file.dentry.clone());
        if let Some(dentry) = entry {
            self.flush_times_at(&fs, &dentry, CopyUp::TimestampWriteback)?;
        }
        Ok(())
    }
}
