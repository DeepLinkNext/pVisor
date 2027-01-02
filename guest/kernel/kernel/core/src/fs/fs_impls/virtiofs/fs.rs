// SPDX-License-Identifier: MPL-2.0

//! Virtio-fs filesystem wiring.
//!
//! This module defines the filesystem type and objects for virtio-fs.

use aster_fuse::{
    EntryReply, FUSE_ROOT_ID, FuseFileHandle, FuseNodeId, GetattrFlags, GetattrOperation,
    GetattrReq, Kstatfs, StatfsOperation,
};
use aster_virtio::device::filesystem::device::{self, AttrVersion, FileSystemDevice, FuseSession};
use device_id::DeviceId;

use super::{
    clean_pages::CleanPages,
    data_object::LowerObjects,
    dir_index::DirIndex,
    image_index::{self, ImageIndex},
    inode::{InodeCache, VirtioFsInode},
    wal_stage::{self, WalPages, WalStage},
    wal_stream::{Journal, MAX_RESERVED_WRITE},
};
use crate::{
    fs::{
        file::{StatusFlags, SyncMode},
        pseudofs::AnonDeviceId,
        utils::NAME_MAX,
        vfs::{
            file_system::{FileSystem, FsEventSubscriberStats, SuperBlock},
            inode::{Inode, Metadata},
            registry::{FsCache, FsCreationCtx, FsType},
        },
    },
    prelude::*,
    thread::work_queue::{self, WorkPriority},
};

/// Filesystem magic reported for virtio-fs in `statfs`.
const VIRTIOFS_MAGIC: u64 = 0x6573_5546;

/// Block size reported to `statfs` for virtio-fs.
const BLOCK_SIZE: usize = 4096;

/// The `virtiofs` filesystem type.
pub(super) struct VirtioFsType {
    cache: FsCache<String>,
}

pub(super) static VIRTIOFS_TYPE: VirtioFsType = VirtioFsType {
    cache: FsCache::new(),
};

impl FsType for VirtioFsType {
    type Key = String;

    fn name(&self) -> &'static str {
        "virtiofs"
    }

    fn create(&self, fs_creation_ctx: &FsCreationCtx) -> Result<Arc<dyn FileSystem>> {
        let tag = fs_creation_ctx
            .source()
            .ok_or_else(|| Error::with_message(Errno::EINVAL, "virtiofs source(tag) is required"))?
            .to_string();

        let device = device::find_device_by_tag(&tag)
            .ok_or_else(|| Error::with_message(Errno::ENODEV, "virtiofs device is not found"))?;

        Ok(VirtioFs::new(device, tag)? as Arc<dyn FileSystem>)
    }

    fn obtain_key_and_cache(
        &self,
        fs_creation_ctx: &FsCreationCtx,
    ) -> Option<(String, &FsCache<String>)> {
        let key = fs_creation_ctx.source().map(|tag| tag.to_string())?;

        Some((key, &self.cache))
    }

    fn sysnode(&self) -> Option<Arc<dyn aster_systree::SysNode>> {
        None
    }
}

/// Release clean frames even when the faulting task no longer reads the
/// filesystem. Never hold the mount registry or the WAL stage during unmap.
pub(crate) fn reclaim_for_fault() {
    let mounts = VIRTIOFS_TYPE.cache.try_live::<16>();
    // Skip stale entries, but bound the work if every page is busy.
    for _ in 0..16 {
        for mount in mounts.iter().flatten() {
            let Some(fs) = mount.downcast_ref::<VirtioFs>() else {
                continue;
            };
            fs.prefixes.reclaim();
            if let Some(image) = fs.image() {
                let _ = image.remember_pages(core::iter::empty());
            } else {
                let _ = fs
                    .clean
                    .remember(core::iter::empty(), VirtioFsInode::reclaim_read_page);
            }
            let idle = fs
                .wal
                .get()
                .and_then(|wal| wal.stage.try_lock().map(|stage| stage.idle_pages.clone()));
            if let Some(cache) = idle {
                cache.reclaim_for_fault();
            }
        }
        if crate::vm::check_page_headroom().is_ok() {
            break;
        }
    }
}

/// A mounted virtio-fs filesystem.
pub(super) struct VirtioFs {
    // The superblock stores only the number, not its allocation.
    _anon_device_id: AnonDeviceId,
    sb: SuperBlock,
    root: Arc<VirtioFsInode>,
    image: Option<ImageIndex>,
    pub(super) prefixes: ReadPrefixes<4096, { 8 * 1024 * 1024 }>,
    stable_lower: bool,
    tag: String,
    session: Arc<FuseSession>,
    dir_index: DirIndex,
    inode_cache: InodeCache,
    pub(super) clean: CleanPages<(Weak<VirtioFsInode>, usize, usize)>,
    lower_objects: spin::Once<Mutex<LowerObjects>>,
    wal: spin::Once<WalMount>,
    pending_forgets: Mutex<PendingForgets>,
    fs_event_subscriber_stats: FsEventSubscriberStats,
}

struct WalMount {
    stage: Mutex<WalStage>,
    journal: Arc<Journal>,
}

type ForgetEntries = Vec<(FuseNodeId, u64)>;

#[derive(Default)]
struct PendingForgets {
    // Some means exactly one worker owns the right to take the tail, even if empty.
    tail: Option<ForgetEntries>,
}

enum ForgetWork {
    TakeTail,
    Full(ForgetEntries),
}

impl PendingForgets {
    fn push(&mut self, entry: (FuseNodeId, u64)) -> Option<ForgetWork> {
        let Some(tail) = &mut self.tail else {
            self.tail = Some(vec![entry]);
            return Some(ForgetWork::TakeTail);
        };
        tail.push(entry);
        (tail.len() == FuseSession::FORGET_BATCH_SIZE)
            .then(|| ForgetWork::Full(core::mem::take(tail)))
    }
}

// A slot holds only a successful first range. Never pin a host handle or a live inode.
struct ReadPrefix {
    owner: Weak<VirtioFsInode>,
    scope: (u32, u32),
    bytes: Arc<Vec<u8>>,
}

#[derive(Default)]
struct PrefixSlots {
    entries: BTreeMap<usize, ReadPrefix>,
    bytes: usize,
    cursor: usize,
}

impl PrefixSlots {
    fn evict(&mut self) -> bool {
        let Some(&key) = self
            .entries
            .range(self.cursor..)
            .next()
            .map(|(k, _)| k)
            .or_else(|| self.entries.keys().next())
        else {
            return false;
        };
        self.cursor = key + 1;
        self.bytes -= self.entries.remove(&key).unwrap().bytes.capacity();
        true
    }
}

pub(super) struct ReadPrefixes<const SLOTS: usize, const BUDGET: usize>(Mutex<PrefixSlots>);

impl<const SLOTS: usize, const BUDGET: usize> ReadPrefixes<SLOTS, BUDGET> {
    fn slot(inode: &VirtioFsInode) -> usize {
        inode.nodeid().as_u64() as usize % SLOTS
    }

    pub(super) fn find(
        &self,
        inode: &VirtioFsInode,
        scope: (u32, u32),
        end: usize,
    ) -> Option<Arc<Vec<u8>>> {
        let slots = self.0.try_lock()?;
        let entry = slots.entries.get(&Self::slot(inode))?;
        (entry.scope == scope
            && core::ptr::eq(entry.owner.as_ptr(), inode)
            && entry.bytes.len() >= end)
            .then(|| entry.bytes.clone())
    }

    pub(super) fn insert(&self, inode: &Arc<VirtioFsInode>, scope: (u32, u32), bytes: Vec<u8>) {
        if bytes.is_empty() || bytes.capacity() > 4 * PAGE_SIZE || bytes.capacity() > BUDGET {
            return;
        }
        let key = Self::slot(inode);
        let Some(mut slots) = self.0.try_lock() else {
            return;
        };
        if slots.entries.get(&key).is_some_and(|e| {
            core::ptr::eq(e.owner.as_ptr(), inode.as_ref())
                && e.scope == scope
                && e.bytes.len() >= bytes.len()
        }) {
            return;
        }
        if let Some(old) = slots.entries.remove(&key) {
            slots.bytes -= old.bytes.capacity();
        }
        // Bound the cost of admitting a large prefix into a cache of small files.
        for _ in 0..32 {
            if slots.bytes + bytes.capacity() <= BUDGET || !slots.evict() {
                break;
            }
        }
        if slots.bytes + bytes.capacity() > BUDGET {
            return;
        }
        slots.bytes += bytes.capacity();
        slots.entries.insert(
            key,
            ReadPrefix {
                owner: Arc::downgrade(inode),
                scope,
                bytes: Arc::new(bytes),
            },
        );
    }

    fn reclaim(&self) {
        if let Some(mut slots) = self.0.try_lock() {
            for _ in 0..32 {
                if !slots.evict() {
                    break;
                }
            }
        }
    }
}

impl VirtioFs {
    fn new(device: Arc<FileSystemDevice>, tag: String) -> Result<Arc<Self>> {
        let image = ImageIndex::mount(&tag)?;
        let stable_lower =
            image.is_some() || (tag == image_index::TAG && wal_stage::config().is_some());
        let wal_config = (tag == wal_stage::TAG).then(wal_stage::config).flatten();
        let session = FuseSession::new(device, wal_config.is_some())
            .map_err(|_| Error::with_message(Errno::EIO, "virtiofs FUSE_INIT failed"))?;

        let anon_device_id =
            AnonDeviceId::acquire().expect("no device ID is available for virtiofs");
        let container_dev_id = anon_device_id.id();
        let (sb, image_root, root_attr) = if let Some(image) = &image {
            let mut sb = SuperBlock::new(VIRTIOFS_MAGIC, BLOCK_SIZE, NAME_MAX, container_dev_id);
            sb.files = image.nodes();
            (sb, Some(image.metadata(1, container_dev_id)?), None)
        } else {
            let statfs = session.do_fuse_op(FUSE_ROOT_ID, StatfsOperation)?.st();
            let attr = session.do_fuse_op(
                FUSE_ROOT_ID,
                GetattrOperation::new(GetattrReq::new(
                    GetattrFlags::empty(),
                    FuseFileHandle::new(0),
                )),
            )?;
            (
                SuperBlock::from((container_dev_id, statfs)),
                None,
                Some(attr),
            )
        };

        let fs = Arc::new_cyclic(|weak_fs| {
            let root = if let Some(metadata) = image_root {
                VirtioFsInode::new_image(
                    metadata,
                    weak_fs.clone(),
                    session.bump_attr_version(),
                    None,
                )
            } else {
                VirtioFsInode::new_root(
                    root_attr.unwrap(),
                    weak_fs.clone(),
                    container_dev_id,
                    session.bump_attr_version(),
                )
            };
            let inode_cache = InodeCache::new(&root);

            Self {
                _anon_device_id: anon_device_id,
                sb,
                root,
                image,
                prefixes: ReadPrefixes(Mutex::new(PrefixSlots::default())),
                stable_lower,
                tag,
                dir_index: DirIndex::new(session.clone()),
                session,
                inode_cache,
                clean: CleanPages::new(),
                lower_objects: spin::Once::new(),
                wal: spin::Once::new(),
                pending_forgets: Mutex::new(PendingForgets::default()),
                fs_event_subscriber_stats: FsEventSubscriberStats::new(),
            }
        });
        if let Some(config) = wal_config {
            let stage = WalStage::load(&fs, &fs.root, config)?;
            fs.wal.call_once(|| WalMount {
                journal: stage.idle_pages.journal.clone(),
                stage: Mutex::new(stage),
            });
        }
        Ok(fs)
    }

    pub(super) fn sync_wal(&self) -> Result<()> {
        let wal = self.wal.get().ok_or(Errno::ENODEV)?;
        WalStage::flush_mappings(&wal.stage)?;
        wal.stage.lock().flush_workspace_times()?;
        wal.journal.sync()
    }

    pub(super) fn write_wal(
        &self,
        identity: (u64, u64),
        pages: &Mutex<WalPages>,
        offset: usize,
        reader: &mut VmReader,
        flags: StatusFlags,
    ) -> Result<usize> {
        let wal = self.wal.get().ok_or(Errno::ENODEV)?;
        // Keep one inode's writes, reads and truncates ordered across credit waits.
        // Never acquire its pages while holding the mount's stage lock.
        let mut pages = pages.lock();
        let append = flags.contains(StatusFlags::O_APPEND);
        let mut count = 0;
        while reader.has_remain() {
            let len = reader.remain().min(MAX_RESERVED_WRITE);
            let batch = (|| {
                let mut reservation = wal.journal.reserve_write(len)?;
                WalStage::write(
                    &wal.stage,
                    identity,
                    &mut pages,
                    if append { 0 } else { offset + count },
                    append,
                    reader.clone().limit(len),
                    &mut reservation,
                )
            })();
            let written = match batch {
                Ok(n) => n,
                Err(err) if count == 0 => return Err(err),
                Err(_) => break,
            };
            reader.skip(written);
            count += written;
            if written < len {
                break;
            }
        }
        drop(pages);
        if count != 0 && flags.intersects(StatusFlags::O_SYNC | StatusFlags::O_DSYNC) {
            self.sync_wal()?;
        }
        Ok(count)
    }

    pub(super) fn wal_stage(&self) -> Option<&Mutex<WalStage>> {
        self.wal.get().map(|wal| &wal.stage)
    }

    pub(super) fn image(&self) -> Option<&ImageIndex> {
        self.image.as_ref()
    }

    pub(super) fn session(&self) -> &Arc<FuseSession> {
        &self.session
    }

    pub(super) fn lower_objects(&self) -> &Mutex<LowerObjects> {
        self.lower_objects
            .call_once(|| Mutex::new(LowerObjects::new(crate::vm::mem_total())))
    }

    pub(super) fn defer_forget(self: &Arc<Self>, nodeid: FuseNodeId, count: u64) {
        if count == 0 || nodeid == FUSE_ROOT_ID {
            return;
        }
        let Some(work) = self.pending_forgets.lock().push((nodeid, count)) else {
            return;
        };
        let fs = self.clone();
        work_queue::submit_work_func(
            move || {
                let result = match &work {
                    ForgetWork::Full(entries) => fs.session.forget_many(entries),
                    ForgetWork::TakeTail => {
                        let tail = fs.pending_forgets.lock().tail.take().unwrap();
                        fs.session.forget_many(&tail)
                    }
                };
                if let Err(err) = result {
                    warn!("virtiofs forget submission failed: {:?}", err);
                }
            },
            WorkPriority::Normal,
        );
    }

    pub(super) fn dir_index(&self) -> &DirIndex {
        &self.dir_index
    }

    pub(super) fn inode_cache(&self) -> &InodeCache {
        &self.inode_cache
    }

    /// Returns the device ID of this virtio-fs mount.
    pub(super) fn container_device_id(&self) -> DeviceId {
        self.sb.container_dev_id
    }

    /// Returns the inode and any accepted attributes from the entry reply.
    pub(super) fn lookup_inode_observed(
        self: &Arc<Self>,
        lookup_reply: EntryReply,
        request_attr_version: AttrVersion,
    ) -> Result<(Arc<VirtioFsInode>, Option<Metadata>)> {
        self.inode_cache
            .lookup_inode(lookup_reply, request_attr_version, self)
    }

    /// Inserts a newly created inode into the inode cache.
    pub(super) fn insert_inode_to_cache(&self, inode: &Arc<VirtioFsInode>) {
        self.inode_cache.insert_inode(inode);
    }

    /// Removes an inode from the cache if it is still the cached entry.
    pub(super) fn remove_inode_from_cache(
        &self,
        inode: &VirtioFsInode,
    ) -> Option<Weak<VirtioFsInode>> {
        self.inode_cache.remove_inode(inode)
    }
}

impl From<(DeviceId, Kstatfs)> for SuperBlock {
    fn from((container_dev_id, statfs): (DeviceId, Kstatfs)) -> Self {
        let mut sb = SuperBlock::new(VIRTIOFS_MAGIC, BLOCK_SIZE, NAME_MAX, container_dev_id);

        sb.blocks = statfs.blocks() as usize;
        sb.bfree = statfs.bfree() as usize;
        sb.bavail = statfs.bavail() as usize;
        sb.files = statfs.files() as usize;
        sb.ffree = statfs.ffree() as usize;
        sb.bsize = statfs.bsize() as usize;
        sb.namelen = statfs.namelen() as usize;
        sb.frsize = statfs.frsize() as usize;
        sb
    }
}

impl FileSystem for VirtioFs {
    fn name(&self) -> &'static str {
        "virtiofs"
    }

    fn source(&self) -> Option<&str> {
        Some(&self.tag)
    }

    fn has_stable_namespace(&self) -> bool {
        self.stable_lower
    }

    fn is_wal_stage(&self) -> bool {
        self.wal.get().is_some()
    }

    fn sync(&self) -> Result<()> {
        if self.wal.get().is_some() {
            return self.sync_wal();
        }
        if self.image.is_some() {
            return Ok(());
        }
        let mut first_error = None;
        for inode in self.inode_cache.writeback_inodes()? {
            if let Err(error) = inode.sync(SyncMode::Full) {
                first_error.get_or_insert(error);
            }
        }
        let barrier = match self.session.syncfs().map_err(Error::from) {
            // Older servers may not implement a backing barrier. This is not
            // an acknowledgement of durable host state.
            Err(err) if err.error() == Errno::ENOSYS => Ok(()),
            result => result,
        };
        first_error.map_or(barrier, Err)
    }

    fn root_inode(&self) -> Arc<dyn Inode> {
        self.root.clone()
    }

    fn sb(&self) -> SuperBlock {
        self.sb.clone()
    }

    fn fs_event_subscriber_stats(&self) -> &FsEventSubscriberStats {
        &self.fs_event_subscriber_stats
    }
}

#[cfg(ktest)]
mod tests {
    use aster_fuse::{FuseOperation, ops::forget::BatchForgetOperation};
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn reclaim_forget_ownership_and_counts() {
        let mut pending = PendingForgets::default();
        let entry = |i: usize| (FuseNodeId::new(2 + i as u64 % 3), (1u64 << 40) + i as u64);
        let n = FuseSession::FORGET_BATCH_SIZE;
        for i in 0..2 * n + 1 {
            match pending.push(entry(i)) {
                Some(ForgetWork::TakeTail) => assert_eq!(i, 0),
                Some(ForgetWork::Full(batch)) => {
                    assert_eq!((i + 1) % n, 0);
                    let mut op = BatchForgetOperation(&batch);
                    let mut bytes = vec![0xff; op.body_len()];
                    op.write_body(&mut VmWriter::from(bytes.as_mut_slice()))
                        .unwrap();
                    assert_eq!(bytes.len(), 8 + 16 * n);
                    assert_eq!(bytes[..4], (n as u32).to_ne_bytes());
                    assert_eq!(bytes[4..8], [0; 4]);
                    for (j, record) in bytes[8..].chunks_exact(16).enumerate() {
                        let (node, count) = entry(i + 1 - n + j);
                        assert_eq!(record[..8], node.as_u64().to_ne_bytes());
                        assert_eq!(record[8..], count.to_ne_bytes());
                    }
                }
                None => assert!(i != 0 && (i + 1) % n != 0),
            }
        }
        assert_eq!(pending.tail.take().unwrap(), [entry(2 * n)]);
        assert!(matches!(pending.push(entry(0)), Some(ForgetWork::TakeTail)));
        assert_eq!(pending.tail.take().unwrap(), [entry(0)]);
    }
}
