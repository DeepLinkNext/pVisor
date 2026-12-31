// SPDX-License-Identifier: MPL-2.0

//! Inode cache for `virtiofs`.

#![short_vis_path::add(virtiofs)]

use aster_fuse::{EntryReply, FuseGeneration, FuseNodeId};
use aster_virtio::device::filesystem::device::AttrVersion;

use super::{VirtioFs, VirtioFsInode};
use crate::{fs::vfs::inode::Metadata, prelude::*};

/// In-memory inode cache keyed by FUSE node ID.
pub(in virtiofs) struct InodeCache {
    // A large image walk must not require a contiguous table during growth.
    inodes: RwMutex<BTreeMap<FuseNodeId, Weak<VirtioFsInode>>>,
    // A live mapping can dirty a page again without another inode operation.
    writeback: Mutex<BTreeMap<usize, Weak<VirtioFsInode>>>,
}

impl InodeCache {
    pub(in virtiofs) fn new(root: &Arc<VirtioFsInode>) -> Self {
        let inodes = RwMutex::new(BTreeMap::from_iter([(root.nodeid(), Arc::downgrade(root))]));
        Self {
            inodes,
            writeback: Mutex::new(BTreeMap::new()),
        }
    }

    pub(super) fn track_writeback(&self, inode: &Weak<VirtioFsInode>) {
        // An old open inode can outlive reuse of its FUSE node ID.
        self.writeback
            .lock()
            .insert(inode.as_ptr() as usize, inode.clone());
    }

    pub(super) fn untrack_writeback(&self, inode: &Weak<VirtioFsInode>) {
        self.writeback.lock().remove(&(inode.as_ptr() as usize));
    }

    /// Pin only writeback-capable inodes, releasing the index before any inode lock or I/O.
    pub(in virtiofs) fn writeback_inodes(&self) -> Result<Vec<Arc<VirtioFsInode>>> {
        let inodes = self.writeback.lock();
        let mut live = Vec::new();
        live.try_reserve_exact(inodes.len())
            .map_err(|_| Errno::ENOMEM)?;
        live.extend(inodes.values().filter_map(Weak::upgrade));
        Ok(live)
    }

    pub(in virtiofs) fn try_get_image_inode(
        &self,
        node: FuseNodeId,
        generation: FuseGeneration,
    ) -> Option<Arc<VirtioFsInode>> {
        let inode = self.inodes.try_read()?.get(&node)?.upgrade()?;
        (inode.generation() == generation && inode.public_image_file).then_some(inode)
    }

    pub(super) fn image_inode(
        &self,
        node: FuseNodeId,
        create: impl FnOnce() -> Result<Arc<VirtioFsInode>>,
    ) -> Result<Arc<VirtioFsInode>> {
        let mut inodes = self.inodes.write();
        if let Some(inode) = inodes.get(&node).and_then(Weak::upgrade) {
            return Ok(inode);
        }
        let inode = create()?;
        inodes.insert(node, Arc::downgrade(&inode));
        Ok(inode)
    }

    /// Looks up an inode by FUSE node ID and validates its generation.
    pub(in virtiofs) fn lookup_inode(
        &self,
        lookup_reply: EntryReply,
        request_attr_version: AttrVersion,
        fs: &Arc<VirtioFs>,
    ) -> Result<(Arc<VirtioFsInode>, Option<Metadata>)> {
        let nodeid = lookup_reply.nodeid();

        // An `EntryReply` carries a new lookup reference even when the inode is
        // already cached, so cache hits still need to commit the reply.
        if let Some(inode) = self
            .inodes
            .read()
            .get(&nodeid)
            .and_then(Weak::upgrade)
            .filter(|inode| inode.generation() == lookup_reply.generation())
        {
            // Reusing a cached inode can still fail while committing the
            // returned attributes, because a size or mtime change may require
            // page-cache resize or invalidation. There is no local recovery
            // path for those page-cache errors, so propagate them to the
            // lookup caller.
            let observed = inode.update_from_entry_reply(&lookup_reply, request_attr_version)?;
            return Ok((inode, observed));
        }

        // Recheck after taking the write lock because another thread may have
        // inserted the inode while this lookup waited for exclusive access.
        let mut inode_cache = self.inodes.write();
        if let Some(inode) = inode_cache
            .get(&nodeid)
            .and_then(Weak::upgrade)
            .filter(|inode| inode.generation() == lookup_reply.generation())
        {
            drop(inode_cache);
            // See the first cache-hit path above for why committing a fresh
            // `EntryReply` to a cached inode may still fail.
            let observed = inode.update_from_entry_reply(&lookup_reply, request_attr_version)?;
            return Ok((inode, observed));
        }

        let inode = VirtioFsInode::new_from_entry_reply(lookup_reply, fs);
        let metadata = inode.inner.read().metadata;
        inode_cache.insert(nodeid, Arc::downgrade(&inode));

        Ok((inode, Some(metadata)))
    }

    /// Inserts an inode by FUSE node ID.
    pub(in virtiofs) fn insert_inode(&self, inode: &Arc<VirtioFsInode>) {
        self.inodes
            .write()
            .insert(inode.nodeid(), Arc::downgrade(inode));
    }

    pub(in virtiofs) fn remove_inode(&self, inode: &VirtioFsInode) -> Option<Weak<VirtioFsInode>> {
        let nodeid = inode.nodeid();
        let mut inodes = self.inodes.write();

        if inodes
            .get(&nodeid)
            .is_some_and(|cached_inode| cached_inode.ptr_eq(&inode.weak_self))
        {
            return inodes.remove(&nodeid);
        }

        None
    }
}
