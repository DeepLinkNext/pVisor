// SPDX-License-Identifier: MPL-2.0

//! Inode implementation for `virtiofs`.

mod cache;
mod metadata;
mod ops;
mod page_cache;

pub(super) use ops::read_cached;
pub(super) use page_cache::submit_lower_read;

use core::{
    ops::Range,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use aster_fuse::{
    DirentType, EntryReply, FUSE_ROOT_ID, FuseFileHandle, FuseGeneration, FuseNodeId,
    FuseOpenFlags, LookupCount, ReleaseFlags, ReleaseKind, SetattrReq, SetattrValid,
    ops::{
        create::{CreateOperation, CreateReq},
        link::{LinkOperation, LinkReq},
        mkdir::{MkdirOperation, MkdirReq},
        mknod::{MknodOperation, MknodReq},
        release::ReleaseOptions,
        rename::{RenameOperation, RenameReq},
        rmdir::RmdirOperation,
        symlink::SymlinkOperation,
        unlink::{UnlinkNlinkOperation, UnlinkOperation},
    },
};
use aster_virtio::device::filesystem::device::AttrVersion;
pub(super) use cache::InodeCache;
use device_id::DeviceId;
pub(super) use metadata::metadata_from_attr;

use super::{
    file::{CachePolicy, VirtioFsFile},
    fs::VirtioFs,
    image_index::PackedDescriptor,
    open_handle::{OpenHandles, VirtioFsOpenHandle},
    valid_until,
    wal_stage::WalPages,
};
use crate::fs::vfs::xattr::{XattrName, XattrSetFlags};
use crate::{
    fs::{
        file::{
            AccessMode, CreationFlags, InodeMode, InodeType, PerOpenFileOps, StatusFlags, SyncMode,
        },
        utils::DirentVisitor,
        vfs::{
            file_system::FileSystem,
            inode::{
                Extension, FileOps, Inode, LookupObservation, Metadata, MknodType, RenameMode,
                RevalidationPolicy, SymbolicLink, read_dir_to_end,
            },
            path::Dentry,
        },
    },
    prelude::*,
    process::{Gid, Uid},
    time::clocks::MonotonicCoarseClock,
    vm::page_cache::{PageCache, Vmo},
};

/// Represents a cached virtio-fs inode and its kernel-side state.
pub(super) struct VirtioFsInode {
    nodeid: FuseNodeId,
    generation: FuseGeneration,
    type_: InodeType,
    lookup_count: LookupCount,
    public_image_file: bool,
    packed: Option<Box<PackedDescriptor>>,
    pipe: Option<Box<crate::fs::pipe::Pipe>>,
    image_vmo: spin::Once<Weak<Vmo>>,
    /// The size of this inode.
    ///
    /// This field is intentionally kept outside `inner` to avoid deadlocks.
    /// Since `VirtioFsInode` serves as its own page cache backend, page cache
    /// operations may call back into this inode through the backend interface
    /// to query the EOF position (i.e., the inode size). If the size were stored
    /// inside `inner`, acquiring the `inner` lock would be required, which could
    /// lead to a deadlock given that the `inner` lock may already be held by the
    /// caller of the page cache operation.
    size: AtomicUsize,
    /// The metadata lock also serializes file data I/O for this inode.
    ///
    /// Lock order: `self.entry_valid_until` -> `self.inner`
    ///                 -> `open_handles.handles`
    ///
    /// `lookup_count` is not protected by any lock mentioned above and may be
    /// touched at any time.
    inner: RwMutex<InodeInner>,
    entry_valid_until: Mutex<Duration>,
    open_handles: OpenHandles,
    wal_pages: spin::Once<Box<Mutex<WalPages>>>,
    readonly_open_proof: Mutex<Option<(u32, u32, u32)>>,
    fs: Weak<VirtioFs>,
    extension: Extension,
    weak_self: Weak<Self>,
}

impl VirtioFsInode {
    pub(super) fn wal_pages(
        &self,
        size: usize,
        idle: &super::wal_stage::IdlePages,
    ) -> Result<&Mutex<WalPages>> {
        if let Some(pages) = self.wal_pages.get() {
            return Ok(pages);
        }
        let pages = Box::new(Mutex::new(WalPages::from_baseline(
            self.weak_self.clone(),
            size,
            idle.clone(),
        )?));
        Ok(self.wal_pages.call_once(|| pages))
    }

    pub(super) fn cached_metadata(&self) -> Metadata {
        self.inner.read().metadata
    }

    /// Creates the root inode.
    pub(super) fn new_root(
        root_attr: aster_fuse::FuseAttrReply,
        fs: Weak<VirtioFs>,
        container_device_id: DeviceId,
        attr_version: AttrVersion,
    ) -> Arc<Self> {
        Self::new(
            FUSE_ROOT_ID,
            FuseGeneration::new(0),
            false,
            metadata_from_attr(root_attr.attr(), container_device_id),
            fs,
            Duration::MAX,
            valid_until(root_attr.attr_valid(), root_attr.attr_valid_nsec()),
            attr_version,
            None,
        )
    }

    /// Creates an inode from a fresh FUSE entry reply.
    pub(super) fn new_from_entry_reply(entry_reply: EntryReply, fs: &Arc<VirtioFs>) -> Arc<Self> {
        Self::new(
            entry_reply.nodeid(),
            entry_reply.generation(),
            fs.session().supports_image_read() && entry_reply.attr().public_image_file(),
            metadata_from_attr(entry_reply.attr(), fs.container_device_id()),
            Arc::downgrade(fs),
            valid_until(entry_reply.entry_valid(), entry_reply.entry_valid_nsec()),
            valid_until(entry_reply.attr_valid(), entry_reply.attr_valid_nsec()),
            fs.session().bump_attr_version(),
            None,
        )
    }

    pub(super) fn new_image(
        metadata: Metadata,
        fs: Weak<VirtioFs>,
        version: AttrVersion,
        packed: Option<Box<PackedDescriptor>>,
    ) -> Arc<Self> {
        Self::new(
            FuseNodeId::new(metadata.ino),
            FuseGeneration::new(0),
            false,
            metadata,
            fs,
            Duration::MAX,
            Duration::MAX,
            version,
            packed,
        )
    }

    fn new(
        nodeid: FuseNodeId,
        generation: FuseGeneration,
        public_image_file: bool,
        metadata: Metadata,
        fs: Weak<VirtioFs>,
        entry_valid_until: Duration,
        attr_valid_until: Duration,
        attr_version: AttrVersion,
        packed: Option<Box<PackedDescriptor>>,
    ) -> Arc<Self> {
        Arc::new_cyclic(|weak_self| Self {
            nodeid,
            generation,
            type_: metadata.type_,
            lookup_count: LookupCount::initial(),
            public_image_file,
            packed,
            pipe: (metadata.type_ == InodeType::NamedPipe)
                .then(|| Box::new(crate::fs::pipe::Pipe::new())),
            image_vmo: spin::Once::new(),
            size: AtomicUsize::new(metadata.size),
            inner: RwMutex::new(InodeInner {
                page_cache: None,
                metadata,
                attr_valid_until,
                no_set_id_until: attr_valid_until,
                data_epoch: None,
                attr_version,
            }),
            entry_valid_until: Mutex::new(entry_valid_until),
            open_handles: OpenHandles::new(),
            wal_pages: spin::Once::new(),
            readonly_open_proof: Mutex::new(None),
            fs,
            extension: Extension::new(),
            weak_self: weak_self.clone(),
        })
    }

    pub(super) fn fs_ref(&self) -> Arc<VirtioFs> {
        self.fs.upgrade().unwrap()
    }

    pub(super) fn nodeid(&self) -> FuseNodeId {
        self.nodeid
    }

    pub(super) fn generation(&self) -> FuseGeneration {
        self.generation
    }

    pub(super) fn size(&self) -> usize {
        self.size.load(Ordering::Acquire)
    }

    fn ensure_page_cache<'a>(&self, inner: &'a mut InodeInner) -> Result<&'a mut InodePages> {
        if inner.page_cache.is_none() {
            let pages = PageCache::new_with_backend(self.size(), self.weak_self.clone())?;
            if self.fs_ref().image().is_some() {
                self.image_vmo.call_once(|| Arc::downgrade(pages.as_vmo()));
            }
            inner.page_cache = Some(InodePages {
                pages,
                exposed: false,
            });
        }
        Ok(inner.page_cache.as_mut().unwrap())
    }

    fn open_directory_for_read(&self) -> Result<Arc<VirtioFsOpenHandle>> {
        let handle = self.open_directory_handle(AccessMode::O_RDONLY, StatusFlags::empty())?;
        if !handle
            .open_flags()
            .contains(FuseOpenFlags::FOPEN_KEEP_CACHE)
        {
            self.invalidate_whole_page_cache()?;
        }
        Ok(handle)
    }

    pub(super) fn expose_page_cache(&self) -> Result<Arc<Vmo>> {
        let mut inner = self.inner.write();
        inner.data_epoch = None;
        let cache = self.ensure_page_cache(&mut inner)?;
        if !cache.exposed {
            let fs = self.fs_ref();
            if fs.image().is_none() && fs.wal_stage().is_none() {
                fs.inode_cache().track_writeback(&self.weak_self);
            }
        }
        Ok(cache.expose())
    }

    /// Updates a cached inode with a fresh FUSE entry reply.
    ///
    /// A successful entry reply gives the client one additional lookup
    /// reference and a refreshed directory-entry TTL. Even though the inode
    /// object already exists, the cached lookup count and metadata still need
    /// to observe the reply before the inode is returned to VFS.
    pub(super) fn update_from_entry_reply(
        &self,
        entry_reply: &EntryReply,
        request_attr_version: AttrVersion,
    ) -> Result<Option<Metadata>> {
        let observed = self.commit_entry_reply(
            entry_reply,
            request_attr_version,
            metadata::StaleAttrAction::Discard,
        )?;
        *self.entry_valid_until.lock() =
            valid_until(entry_reply.entry_valid(), entry_reply.entry_valid_nsec());
        Ok(observed)
    }

    fn type_(&self) -> InodeType {
        self.type_
    }
}

/// An inode timestamp field updated through `SETATTR`.
pub(super) enum TimeField {
    /// The last access timestamp.
    Access,
    /// The last metadata change timestamp.
    Change,
    /// The last content modification timestamp.
    Modify,
}

/// A write offset resolved while holding the inode inner lock.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WriteOffset {
    /// Writes at the caller-provided absolute offset.
    Absolute(usize),
    /// Writes at the current end of file.
    Append,
}

struct InodePages {
    pages: PageCache,
    /// Once a VMO escapes the inode lock, mappings may dirty pages independently.
    exposed: bool,
}

impl InodePages {
    fn expose(&mut self) -> Arc<Vmo> {
        self.exposed = true;
        self.pages.as_vmo().clone()
    }

    fn writeback_cache(&mut self) -> Option<&mut PageCache> {
        self.exposed.then_some(&mut self.pages)
    }

    fn invalidate(&self, range: Range<usize>) -> Result<()> {
        if self.exposed {
            self.pages.invalidate_range(range)
        } else {
            self.pages.evict_range(range)
        }
    }
}

struct InodeInner {
    page_cache: Option<InodePages>,
    metadata: Metadata,
    attr_valid_until: Duration,
    no_set_id_until: Duration,
    // Only certifies clean buffered data and EOF, never permissions or names.
    data_epoch: Option<u64>,
    attr_version: AttrVersion,
}

impl InodeInner {
    /// Invalidates the whole page cache, if any.
    fn invalidate_page_cache(&self) -> Result<()> {
        let Some(cache) = &self.page_cache else {
            return Ok(());
        };

        cache.invalidate(0..cache.pages.size())
    }

    /// Returns whether cached attributes are still inside the server TTL.
    fn is_attr_valid(&self, now: Duration) -> bool {
        now < self.attr_valid_until
    }

    /// Returns whether an incoming attribute reply can replace cached metadata.
    fn accepts_attr_version(&self, incoming: AttrVersion) -> bool {
        incoming >= self.attr_version
    }

    fn page_cache(&self) -> Option<&PageCache> {
        self.page_cache.as_ref().map(|cache| &cache.pages)
    }

    fn page_cache_mut(&mut self) -> Option<&mut PageCache> {
        self.page_cache.as_mut().map(|cache| &mut cache.pages)
    }

    fn writeback_cache(&mut self) -> Option<&mut PageCache> {
        self.page_cache.as_mut()?.writeback_cache()
    }
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn vmo_exposure_permanently_requires_writeback() {
        let mut cache = InodePages {
            pages: PageCache::new_anon(PAGE_SIZE).unwrap(),
            exposed: false,
        };
        assert!(cache.writeback_cache().is_none());
        let mapped = cache.expose();
        assert!(Arc::ptr_eq(
            cache.writeback_cache().unwrap().as_vmo(),
            &mapped
        ));
        drop(mapped);
        assert!(cache.writeback_cache().is_some());
    }
}

impl Inode for VirtioFsInode {
    fn seek_extent(&self, offset: usize, eof: usize, data: bool) -> Result<usize> {
        let fs = self.fs_ref();
        if let Some(stage) = fs.wal_stage() {
            let state = stage.lock();
            if state.can_write_baseline(self.ino()) {
                let (object, pages) = state.baseline_pages(self)?;
                drop(state);
                let pages = pages.lock();
                pages.flush_mapped(stage, self.ino(), object)?;
                return pages.seek_extent(offset, eof, data);
            }
        }
        Ok(if data { offset } else { eof })
    }

    fn size(&self) -> usize {
        let fs = self.fs_ref();
        if let Some(stage) = fs.wal_stage()
            && let Ok(metadata) = stage.lock().metadata(self.ino())
        {
            return metadata.size;
        }
        self.size()
    }

    fn resize(&self, _self_dentry: &Dentry, new_size: usize) -> Result<()> {
        let fs = self.fs_ref();
        if let Some(stage) = fs.wal_stage() {
            let (object, pages) = stage.lock().baseline_pages(self)?;
            let mut pages = pages.lock();
            return stage
                .lock()
                .resize(self.ino(), object, &mut pages, new_size);
        }
        if self.type_() != InodeType::File {
            return_errno_with_message!(Errno::EISDIR, "resize on non-regular file");
        }

        let size = u64::try_from(new_size)
            .map_err(|_| Error::with_message(Errno::EFBIG, "virtiofs resize size too large"))?;

        let setattr_req = SetattrReq::new(SetattrValid::FATTR_SIZE).set_size(size);
        self.setattr(setattr_req)
    }

    fn get_xattr(&self, name: XattrName, out: &mut VmWriter) -> Result<usize> {
        let fs = self.fs_ref();
        if let Some(image) = fs.image() {
            return image.read_xattr(self.ino(), Some(name.full_name()), out);
        }
        let stage = fs.wal_stage().ok_or(Errno::EOPNOTSUPP)?;
        stage.lock().get_xattr(self.ino(), name.full_name(), out)
    }
    fn list_xattr(
        &self,
        _namespace: crate::fs::vfs::xattr::XattrNamespace,
        out: &mut VmWriter,
    ) -> Result<usize> {
        let fs = self.fs_ref();
        if let Some(image) = fs.image() {
            return image.read_xattr(self.ino(), None, out);
        }
        let stage = fs.wal_stage().ok_or(Errno::EOPNOTSUPP)?;
        stage.lock().list_xattr(self.ino(), out)
    }
    fn set_xattr(
        &self,
        _: &Dentry,
        name: XattrName,
        input: &mut VmReader,
        flags: XattrSetFlags,
    ) -> Result<()> {
        let fs = self.fs_ref();
        let stage = fs.wal_stage().ok_or(Errno::EOPNOTSUPP)?;
        stage
            .lock()
            .set_xattr(self.ino(), name.full_name(), Some(input), flags)
    }
    fn remove_xattr(&self, _: &Dentry, name: XattrName) -> Result<()> {
        let fs = self.fs_ref();
        let stage = fs.wal_stage().ok_or(Errno::EOPNOTSUPP)?;
        stage.lock().set_xattr(
            self.ino(),
            name.full_name(),
            None,
            XattrSetFlags::REPLACE_ONLY,
        )
    }
    fn metadata(&self) -> Result<Metadata> {
        let fs = self.fs_ref();
        if let Some(stage) = fs.wal_stage() {
            return stage.lock().metadata(self.ino());
        }
        if fs.image().is_none() {
            self.revalidate_attr(None)?;
        }
        Ok(self.cached_metadata())
    }

    fn open_metadata(&self, open: Option<&dyn PerOpenFileOps>) -> Result<Metadata> {
        let fs = self.fs_ref();
        if let Some(stage) = fs.wal_stage() {
            return stage.lock().metadata(self.ino());
        }
        if let Some(fh) = open
            .and_then(|open| (open as &dyn Any).downcast_ref::<VirtioFsFile>())
            .and_then(VirtioFsFile::lower_handle)
        {
            self.handle_metadata(fh)
        } else {
            self.metadata()
        }
    }

    fn ino(&self) -> u64 {
        self.nodeid().as_u64()
    }

    fn type_(&self) -> InodeType {
        self.type_
    }

    fn mode(&self) -> Result<InodeMode> {
        Ok(self.metadata()?.mode)
    }

    fn set_id_mode_for_write(&self) -> Result<Option<InodeMode>> {
        let now = MonotonicCoarseClock::get().read_time();
        let set_id = InodeMode::S_ISUID | InodeMode::S_ISGID;
        {
            let inner = self.inner.read();
            if now < inner.no_set_id_until && !inner.metadata.mode.intersects(set_id) {
                return Ok(None);
            }
        }
        let mode = self.mode()?;
        Ok(mode.intersects(set_id).then_some(mode))
    }

    fn set_mode(&self, _self_dentry: &Dentry, mode: InodeMode) -> Result<()> {
        if let Some(stage) = self.fs_ref().wal_stage() {
            return stage.lock().chmod(self.ino(), mode);
        }
        let mode_bits = self.type_() as u32 | u32::from(mode.bits());
        let setattr_req = SetattrReq::new(SetattrValid::FATTR_MODE).set_mode(mode_bits);
        self.setattr(setattr_req)
    }

    fn set_ownership(&self, _dentry: &Dentry, uid: Option<Uid>, gid: Option<Gid>) -> Result<()> {
        if let Some(stage) = self.fs_ref().wal_stage() {
            return stage.lock().chown(self.ino(), uid, gid);
        }
        if let Some(uid) = uid {
            self.setattr(SetattrReq::new(SetattrValid::FATTR_UID).set_uid(uid.into()))?;
        }
        if let Some(gid) = gid {
            self.setattr(SetattrReq::new(SetattrValid::FATTR_GID).set_gid(gid.into()))?;
        }
        Ok(())
    }

    fn owner(&self) -> Result<Uid> {
        Ok(self.metadata()?.uid)
    }

    fn set_owner(&self, dentry: &Dentry, uid: Uid) -> Result<()> {
        self.set_ownership(dentry, Some(uid), None)
    }

    fn group(&self) -> Result<Gid> {
        Ok(self.metadata()?.gid)
    }

    fn set_group(&self, dentry: &Dentry, gid: Gid) -> Result<()> {
        self.set_ownership(dentry, None, Some(gid))
    }

    fn atime(&self) -> Duration {
        self.inner.read().metadata.last_access_at
    }

    fn set_atime(&self, _self_dentry: &Dentry, time: Duration) {
        if self.fs_ref().image().is_none() {
            self.set_time(TimeField::Access, time);
        }
    }

    fn mtime(&self) -> Duration {
        self.inner.read().metadata.last_modify_at
    }

    fn set_mtime(&self, _self_dentry: &Dentry, time: Duration) {
        self.set_time(TimeField::Modify, time);
    }

    fn ctime(&self) -> Duration {
        self.inner.read().metadata.last_meta_change_at
    }

    fn set_ctime(&self, _self_dentry: &Dentry, time: Duration) {
        self.set_time(TimeField::Change, time);
    }

    fn set_times(
        &self,
        _: &Dentry,
        atime: Option<Duration>,
        mtime: Option<Duration>,
        ctime: Duration,
    ) -> Result<()> {
        if let Some(stage) = self.fs_ref().wal_stage() {
            return stage.lock().set_times(self.ino(), atime, mtime, ctime);
        }
        let mut req =
            SetattrReq::new(SetattrValid::empty()).set_ctime(ctime.as_secs(), ctime.subsec_nanos());
        if let Some(t) = atime {
            req = req.set_atime(t.as_secs(), t.subsec_nanos());
        }
        if let Some(t) = mtime {
            req = req.set_mtime(t.as_secs(), t.subsec_nanos());
        }
        self.setattr(req)
    }

    fn page_cache(&self) -> Option<Arc<Vmo>> {
        if !self.type_.is_regular_file() {
            return None;
        }
        let fs = self.fs_ref();
        if let Some(stage) = fs.wal_stage() {
            let mut state = stage.lock();
            if state.can_write_baseline(self.ino()) {
                let (object, pages) = state.baseline_pages(self).ok()?;
                state.track_mapping(object);
                drop(state);
                return Some(pages.lock().vmo());
            }
        }
        self.expose_page_cache().ok()
    }

    fn open(
        &self,
        _self_dentry: &Dentry,
        access_mode: AccessMode,
        status_flags: StatusFlags,
    ) -> Option<Result<Box<dyn PerOpenFileOps>>> {
        let fs = self.fs_ref();
        if fs.image().is_some() {
            if let Some(pipe) = &self.pipe {
                return Some(pipe.open_named(access_mode, status_flags));
            }
            if self.type_ == InodeType::Socket {
                return Some(Err(Errno::ENXIO.into()));
            }
            return access_mode.is_writable().then(|| Err(Errno::EROFS.into()));
        }
        if let Some(stage) = fs.wal_stage() {
            if self.type_ == InodeType::Dir {
                // Use inode readdir and the per-fd VFS cursor.
                return None;
            }
            if status_flags.contains(StatusFlags::O_DIRECT) {
                return Some(Err(Error::new(Errno::EOPNOTSUPP)));
            }
            if access_mode.is_writable() && !stage.lock().can_write_baseline(self.ino()) {
                return Some(Err(Error::new(Errno::EROFS)));
            }
        }
        match self.type_ {
            InodeType::File => Some(self.open_file(access_mode, status_flags)),
            InodeType::Dir => Some(self.open_directory(access_mode, status_flags)),
            // TODO: Support opening special files like device files and named pipes.
            _ => Some(Err(Error::with_message(
                Errno::EOPNOTSUPP,
                "opening this virtiofs inode type is not supported",
            ))),
        }
    }

    fn lookup(&self, name: &str) -> Result<Arc<dyn Inode>> {
        match self.lookup_observed(name)? {
            LookupObservation::Present(inode, _) => Ok(inode),
            LookupObservation::AbsentUntil(_) => Err(Error::new(Errno::ENOENT)),
        }
    }

    fn immutable_child_metadata(&self, name: &str) -> Result<Option<Metadata>> {
        let fs = self.fs_ref();
        let Some(image) = fs.image() else {
            return Ok(None);
        };
        if fs.wal_stage().is_some() {
            return Ok(None);
        }
        let Some(id) = image.lookup(self.ino(), name)? else {
            return Ok(None);
        };
        let metadata = image.metadata(id, fs.container_device_id())?;
        if metadata.type_ == InodeType::File {
            // Match the validation performed by a full image lookup.
            image.packed_descriptor(id)?;
        }
        Ok(Some(metadata))
    }

    fn lookup_observed(&self, name: &str) -> Result<LookupObservation> {
        let fs = self.fs_ref();
        if let Some(stage) = fs.wal_stage() {
            let stage = stage.lock();
            let inode = stage.lookup(self.ino(), name)?;
            let metadata = stage.metadata(inode.ino())?;
            return Ok(LookupObservation::Present(inode, Some(metadata)));
        }
        if let Some(image) = fs.image() {
            let Some(id) = image.lookup(self.ino(), name)? else {
                return Ok(LookupObservation::AbsentUntil(Duration::MAX));
            };
            let ino = FuseNodeId::new(id);
            let inode = fs.inode_cache().image_inode(ino, || {
                let metadata = image.metadata(id, fs.container_device_id())?;
                Ok(Self::new_image(
                    metadata,
                    Arc::downgrade(&fs),
                    fs.session().bump_attr_version(),
                    if metadata.type_ == InodeType::File {
                        image.packed_descriptor(id)?
                    } else {
                        None
                    },
                ))
            })?;
            let metadata = inode.cached_metadata();
            return Ok(LookupObservation::Present(inode, Some(metadata)));
        }
        let (lookup_reply, request_attr_version) = fs.dir_index().lookup(self.nodeid(), name)?;

        if lookup_reply.nodeid().as_u64() == 0 {
            return Ok(LookupObservation::AbsentUntil(valid_until(
                lookup_reply.entry_valid(),
                lookup_reply.entry_valid_nsec(),
            )));
        }
        let (inode, observed) = fs.lookup_inode_observed(lookup_reply, request_attr_version)?;
        Ok(LookupObservation::Present(inode, observed))
    }

    fn create(
        &self,
        _self_dentry: &Dentry,
        name: &str,
        type_: InodeType,
        mode: InodeMode,
    ) -> Result<Arc<dyn Inode>> {
        let fs = self.fs_ref();
        if let Some(stage) = fs.wal_stage() {
            return stage.lock().create(&fs, self.ino(), name, type_, mode);
        }
        let parent_nodeid = self.nodeid();
        let create_reply = match type_ {
            InodeType::File => fs.session().do_fuse_op(
                parent_nodeid,
                MknodOperation::new(
                    MknodReq::new(InodeType::File as u32 | u32::from(mode.bits()), 0),
                    name,
                ),
            )?,
            InodeType::Dir => fs.session().do_fuse_op(
                parent_nodeid,
                MkdirOperation::new(
                    MkdirReq::new(InodeType::Dir as u32 | u32::from(mode.bits())),
                    name,
                ),
            )?,
            InodeType::Socket => fs.session().do_fuse_op(
                parent_nodeid,
                MknodOperation::new(
                    MknodReq::new(InodeType::Socket as u32 | u32::from(mode.bits()), 0),
                    name,
                ),
            )?,
            _ => {
                return_errno_with_message!(
                    Errno::EOPNOTSUPP,
                    "virtiofs create supports file/dir/socket only"
                )
            }
        };

        let child = VirtioFsInode::new_from_entry_reply(create_reply, &fs);
        fs.insert_inode_to_cache(&child);

        Ok(child)
    }

    fn mknod(
        &self,
        _: &Dentry,
        name: &str,
        mode: InodeMode,
        kind: MknodType,
    ) -> Result<Arc<dyn Inode>> {
        // The seeded WAL upper is a VirtioFsInode, unlike directories created after boot.
        let fs = self.fs_ref();
        let stage = fs.wal_stage().ok_or_else(|| Error::new(Errno::ENOTDIR))?;
        let node = super::wal_file::WalNode::special(kind, mode)?;
        stage.lock().create_node(&fs, self.ino(), name, mode, node)
    }

    fn can_create_without_lookup(&self) -> bool {
        self.nodeid() != FUSE_ROOT_ID && self.fs_ref().session().supports_metadata_ops()
    }

    fn create_exclusive_open(
        &self,
        name: &str,
        mode: InodeMode,
        access: AccessMode,
        flags: StatusFlags,
    ) -> Option<Result<(Arc<dyn Inode>, Box<dyn PerOpenFileOps>)>> {
        let fs = self.fs_ref();
        if fs.wal_stage().is_some() {
            // Use the ordinary VFS create path, not remote open handles.
            return None;
        }
        let wire_flags =
            access as u32 | flags.bits() | (CreationFlags::O_CREAT | CreationFlags::O_EXCL).bits();
        let mode = InodeType::File as u32 | u32::from(mode.bits());
        let reply = fs.session().do_fuse_op(
            self.nodeid(),
            CreateOperation::new(CreateReq::new(wire_flags, mode), name),
        );
        let (entry, open) = match reply.map_err(Error::from) {
            Ok(reply) => reply,
            Err(err) if err.error() == Errno::ENOSYS => return None,
            Err(err) => return Some(Err(err)),
        };
        let inode = VirtioFsInode::new_from_entry_reply(entry, &fs);
        let handle = VirtioFsOpenHandle::new(
            open.fh(),
            inode.nodeid(),
            access,
            flags,
            open.open_flags(),
            inode.fs.clone(),
            ReleaseOptions::new(ReleaseKind::File, ReleaseFlags::RELEASE_FLUSH),
        );
        if inode.type_() != InodeType::File {
            return Some(Err(Error::with_message(
                Errno::EIO,
                "virtiofs CREATE did not return a regular file",
            )));
        }
        let policy = if flags.contains(StatusFlags::O_DIRECT)
            || open.open_flags().contains(FuseOpenFlags::FOPEN_DIRECT_IO)
        {
            CachePolicy::Direct
        } else {
            inode.open_handles.insert(&handle);
            CachePolicy::Cached
        };
        fs.insert_inode_to_cache(&inode);
        self.expire_attr_cache();
        let file = Box::new(VirtioFsFile::new(inode.clone(), handle, policy));
        Some(Ok((inode, file)))
    }

    fn create_symlink(
        &self,
        _self_dentry: &Dentry,
        name: &str,
        target: &str,
        mode: InodeMode,
    ) -> Result<Arc<dyn Inode>> {
        let fs = self.fs_ref();
        if let Some(stage) = fs.wal_stage() {
            return stage.lock().create_node(
                &fs,
                self.ino(),
                name,
                mode,
                super::wal_file::WalNode::Symlink(target.into()),
            );
        }
        let child = {
            let entry_reply = fs
                .session()
                .do_fuse_op(self.nodeid(), SymlinkOperation::new(name, target))?;
            VirtioFsInode::new_from_entry_reply(entry_reply, &fs)
        };
        fs.insert_inode_to_cache(&child);

        Ok(child)
    }

    fn link(&self, _self_dentry: &Dentry, old_dentry: &Dentry, name: &str) -> Result<()> {
        if let Some(stage) = self.fs_ref().wal_stage() {
            return stage.lock().link(self.ino(), name, old_dentry.inode());
        }
        let old = old_dentry.inode().downcast_ref::<VirtioFsInode>().unwrap();

        let fs = self.fs_ref();
        let request_attr_version = fs.session().snapshot_attr_version();
        let link_reply = fs.session().do_fuse_op(
            self.nodeid(),
            LinkOperation::new(LinkReq::new(old.nodeid()), name),
        )?;
        old.commit_entry_reply(
            &link_reply,
            request_attr_version,
            metadata::StaleAttrAction::MergeLink,
        )?;

        Ok(())
    }

    fn unlink(&self, child_dentry: &Dentry) -> Result<()> {
        self.unlink_observed(child_dentry).map(|_| ())
    }

    fn unlink_observed(&self, child_dentry: &Dentry) -> Result<Option<usize>> {
        let fs = self.fs_ref();
        let name = child_dentry.name();
        if let Some(stage) = fs.wal_stage() {
            return stage.lock().unlink(self.ino(), &name).map(|_| None);
        }
        let child = child_dentry
            .inode()
            .downcast_ref::<VirtioFsInode>()
            .unwrap();

        let op = UnlinkOperation::new(&name);
        let count = if fs.session().supports_metadata_ops() {
            fs.session()
                .do_fuse_op(self.nodeid(), UnlinkNlinkOperation(child.nodeid(), op))?
        } else {
            fs.session().do_fuse_op(self.nodeid(), op)?;
            None
        };

        self.expire_attr_cache();
        child.expire_attr_cache();

        Ok(count)
    }

    fn rmdir(&self, child_dentry: &Dentry) -> Result<()> {
        let fs = self.fs_ref();
        if let Some(stage) = fs.wal_stage() {
            return stage.lock().rmdir(self.ino(), &child_dentry.name());
        }
        let name = child_dentry.name();
        let child = child_dentry
            .inode()
            .downcast_ref::<VirtioFsInode>()
            .unwrap();

        fs.session()
            .do_fuse_op(self.nodeid(), RmdirOperation::new(&name))?;

        self.expire_attr_cache();
        child.expire_attr_cache();

        Ok(())
    }

    fn rename(
        &self,
        old_child_dentry: &Dentry,
        new_dir_dentry: &Dentry,
        new_name: &str,
        replaced_inode: Option<&Arc<dyn Inode>>,
        mode: RenameMode,
    ) -> Result<()> {
        let fs = self.fs_ref();
        if let Some(stage) = fs.wal_stage() {
            return stage.lock().rename_to(
                &fs,
                self.ino(),
                &old_child_dentry.name(),
                new_dir_dentry,
                new_name,
                mode,
            );
        }
        if mode == RenameMode::Exchange {
            return_errno_with_message!(
                Errno::EINVAL,
                "RENAME_EXCHANGE is not supported on virtiofs"
            );
        }

        let new_dir_inode = new_dir_dentry
            .inode()
            .downcast_ref::<VirtioFsInode>()
            .ok_or_else(|| Error::new(Errno::EXDEV))?;
        let new_fs = new_dir_inode.fs_ref();
        if new_fs.wal_stage().is_some() {
            return_errno!(Errno::EXDEV);
        }
        let old_inode = old_child_dentry
            .inode()
            .downcast_ref::<VirtioFsInode>()
            .unwrap();
        let replaced_inode =
            replaced_inode.map(|inode| inode.downcast_ref::<VirtioFsInode>().unwrap());
        let old_name = old_child_dentry.name();

        // TODO: Invalidate the stale positive dentry for `old_name`
        // when encountering `ENOENT` once the rename interface can
        // pass the cached old dentry down.
        fs.session().do_fuse_op(
            self.nodeid(),
            RenameOperation::new(RenameReq::new(new_dir_inode.nodeid()), &old_name, new_name),
        )?;

        self.expire_attr_cache();
        if self.nodeid() != new_dir_inode.nodeid() {
            new_dir_inode.expire_attr_cache();
        }
        old_inode.expire_attr_cache();
        if let Some(replaced_inode) = replaced_inode {
            replaced_inode.expire_attr_cache();
        }

        Ok(())
    }

    fn sync(&self, _mode: SyncMode) -> Result<()> {
        let fs = self.fs_ref();
        if fs.wal_stage().is_some() {
            return fs.sync_wal();
        }
        let mut inner = self.inner.write();
        let Some(page_cache) = inner.writeback_cache() else {
            return Ok(());
        };
        let cached_size = page_cache.size();
        if cached_size > 0 {
            page_cache.flush_range(0..cached_size)?;
        }

        Ok(())
    }

    fn sync_range(&self, range: Range<usize>, write: bool) -> Result<()> {
        let fs = self.fs_ref();
        if fs.wal_stage().is_some() {
            return if write { fs.sync_wal() } else { Ok(()) };
        }
        // Ordinary writeback holds this lock until all submitted pages complete.
        let mut inner = self.inner.write();
        if write {
            if let Some(cache) = inner.writeback_cache() {
                let end = range.end.min(cache.size());
                if range.start < end {
                    cache.flush_range(range.start..end)?;
                }
            }
        }
        Ok(())
    }

    fn fs(&self) -> Arc<dyn FileSystem> {
        self.fs_ref()
    }

    fn revalidation_policy(&self) -> RevalidationPolicy {
        if self.fs_ref().image().is_some() {
            return RevalidationPolicy::empty();
        }
        match self.type_ {
            InodeType::Dir => {
                RevalidationPolicy::REVALIDATE_EXISTS | RevalidationPolicy::REVALIDATE_ABSENT
            }
            _ => RevalidationPolicy::empty(),
        }
    }

    fn confirms_mountpoint(&self, name: &str, child: &dyn Inode) -> bool {
        let fs = self.fs_ref();
        let Some(child) = child.downcast_ref::<Self>() else {
            return false;
        };
        self.nodeid() == FUSE_ROOT_ID
            && fs.session().can_check_mountpoint()
            && child.type_ == InodeType::Dir
            && fs
                .session()
                .do_fuse_op(
                    child.nodeid(),
                    aster_fuse::ops::lookup::CheckMountpointOperation::new(name),
                )
                .is_ok()
    }

    fn revalidate_exists(&self, name: &str, child: &dyn Inode) -> bool {
        self.revalidate_exists_observed(name, child).is_some()
    }

    fn revalidate_exists_observed(
        &self,
        name: &str,
        child: &dyn Inode,
    ) -> Option<Option<Metadata>> {
        let fs = self.fs_ref();
        if let Some(stage) = fs.wal_stage() {
            let stage = stage.lock();
            let current = stage.lookup(self.ino(), name).ok()?;
            return (current.ino() == child.ino()).then(|| stage.metadata(child.ino()).ok());
        }
        let child = child.downcast_ref::<VirtioFsInode>()?;
        if fs.image().is_some() {
            return Some(Some(child.cached_metadata()));
        }
        child.revalidate_lookup(self.nodeid(), name).ok()
    }

    fn can_prune_child(&self, _name: &str, child: &dyn Inode) -> bool {
        let Some(child) = child.downcast_ref::<Self>() else {
            return false;
        };
        child.extension.is_empty()
            && (self.fs_ref().image().is_some()
                || child
                    .entry_valid_until
                    .try_lock()
                    .is_some_and(|until| MonotonicCoarseClock::get().read_time() >= *until))
            && child
                .inner
                .try_read()
                .is_some_and(|inner| inner.page_cache.is_none())
    }

    fn revalidate_absent(&self, name: &str) -> bool {
        let fs = self.fs_ref();
        if let Some(stage) = fs.wal_stage() {
            return stage
                .lock()
                .lookup(self.ino(), name)
                .is_err_and(|err| err.error() == Errno::ENOENT);
        }
        fs.image().is_some()
    }

    fn read_link(&self) -> Result<SymbolicLink> {
        if self.type_ != InodeType::SymLink {
            return_errno_with_message!(Errno::EINVAL, "read_link on non-symlink")
        }

        let fs = self.fs_ref();
        let target = if let Some(image) = fs.image() {
            image.symlink(self.ino())?
        } else {
            fs.session().readlink(self.nodeid())?
        };

        Ok(SymbolicLink::Plain(target))
    }

    fn extension(&self) -> &Extension {
        &self.extension
    }
}

impl FileOps for VirtioFsInode {
    fn read_at(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        status_flags: StatusFlags,
    ) -> Result<usize> {
        if self.type_ != InodeType::File {
            return_errno_with_message!(
                Errno::EBADF,
                "virtiofs inode I/O requires an open file handle"
            );
        }

        if self.fs_ref().image().is_some() {
            if offset >= self.size() || writer.avail() == 0 {
                return Ok(0);
            }
            return self.read_inode_pages(offset, core::slice::from_mut(writer));
        }
        if self.public_image_file && (status_flags - StatusFlags::O_NOATIME).is_empty() {
            if offset >= self.size() || writer.avail() == 0 {
                return Ok(0);
            }
            if offset == 0 {
                self.try_read_image_batch();
            }
            return self.read_inode_pages(offset, core::slice::from_mut(writer));
        }

        let fs = self.fs_ref();
        if fs.session().supports_image_read()
            && (status_flags - StatusFlags::O_NOATIME).is_empty()
            && writer.avail() <= fs.session().max_read() as usize
        {
            // The server authorizes FH zero for each immutable image range.
            match self.direct_read_at(offset, writer, FuseFileHandle::new(0), 0) {
                Err(error) if error.error() == Errno::ENOSYS => {}
                result => return result,
            }
        }

        // `execve` may call `read_at` on the inode directly, bypassing the
        // normal file-open path. Open a transient handle so FUSE I/O still has
        // a server-provided file handle when this inode has no cached open.
        let handle = self.open_transient_handle(AccessMode::O_RDONLY)?;
        let file_flags = AccessMode::O_RDONLY as u32 | status_flags.bits();
        self.direct_read_at(offset, writer, handle.fh(), file_flags)
    }

    fn write_at(
        &self,
        _offset: usize,
        _reader: &mut VmReader,
        _status_flags: StatusFlags,
    ) -> Result<usize> {
        // No current path should call inode-level `write_at` for virtio-fs:
        // normal writes go through the per-open `VirtioFsFile`, which owns the
        // server-provided handle from `FUSE_OPEN`. If a future direct-inode
        // writer appears, it must define the handle semantics explicitly.
        return_errno_with_message!(
            Errno::EOPNOTSUPP,
            "virtiofs inode write_at without an open file handle is not supported"
        )
    }

    fn readdir_at(&self, offset: usize, visitor: &mut dyn DirentVisitor) -> Result<usize> {
        let fs = self.fs_ref();
        if let Some(stage) = fs.wal_stage() {
            return stage.lock().readdir(self.ino(), offset, visitor);
        }
        if let Some(image) = fs.image() {
            return image.readdir(self.ino(), offset, visitor);
        }
        let handle = self.open_directory_for_read()?;
        self.readdir(&handle, offset, visitor, false)
            .map(|(advance, _)| advance)
    }

    fn read_all_dirents(&self, visitor: &mut dyn DirentVisitor) -> Result<()> {
        let fs = self.fs_ref();
        if fs.image().is_some() || !fs.session().supports_image_dir_eof() {
            let mut pages = 0;
            read_dir_to_end(|offset| {
                let advance = self.readdir_at(offset, visitor)?;
                if advance != 0 {
                    pages += 1;
                }
                Ok((advance, false))
            })?;
            if pages == 1 && fs.has_stable_namespace() && fs.image().is_none() {
                fs.dir_index().note_single_page(self.nodeid());
            }
            return Ok(());
        }
        self.read_image_dir_to_end(visitor)
    }
}

impl From<DirentType> for InodeType {
    fn from(type_: DirentType) -> Self {
        match type_ {
            DirentType::Dir => InodeType::Dir,
            DirentType::Regular => InodeType::File,
            DirentType::Link => InodeType::SymLink,
            DirentType::Char => InodeType::CharDevice,
            DirentType::Block => InodeType::BlockDevice,
            DirentType::Fifo => InodeType::NamedPipe,
            DirentType::Sock => InodeType::Socket,
            DirentType::Unknown => InodeType::Unknown,
        }
    }
}
