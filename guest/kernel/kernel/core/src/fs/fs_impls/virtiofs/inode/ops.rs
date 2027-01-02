// SPDX-License-Identifier: MPL-2.0

//! Methods and constructors for `VirtioFsInode`.

#![short_vis_path::add(virtiofs)]

use core::time::Duration;

use aster_fuse::{
    DirOffset, DirentType, EntryReply, FuseAttrReply, FuseDirEntry, FuseFileHandle, FuseOpenFlags,
    GetattrFlags, ReadReq, ReleaseFlags, ReleaseKind, SetattrReq, SetattrValid, WriteFlags,
    WriteReq,
    ops::{
        fallocate::FallocateOperation,
        getattr::{GetattrOperation, GetattrReq},
        init::{FuseInitFlags, FuseInitFlags2},
        open::{OpenOperation, OpenReq, OpendirOperation},
        read_index::ReaddirplusOperation,
        release::ReleaseOptions,
        setattr::SetattrOperation,
    },
};
use aster_virtio::device::filesystem::device::AttrVersion;
use ostd::mm::{VmIo, io::util::HasVmReaderWriter};

use super::{
    super::{
        dir::VirtioFsDir,
        file::{CachePolicy, LazyReadOnlyFile, VirtioFsFile},
        open_handle::VirtioFsOpenHandle,
    },
    InodeInner, TimeField, VirtioFsInode, WriteOffset,
    metadata::{StaleAttrAction, metadata_from_attr},
};
use crate::{
    fs::{
        file::{AccessMode, PerOpenFileOps, StatusFlags},
        utils::{DirentRef, DirentVisitor},
        vfs::inode::{Inode, Metadata, read_dir_to_end},
    },
    prelude::*,
    time::clocks::MonotonicCoarseClock,
    util::read_segments,
};

const MAX_READDIR_BYTES: usize = 32 * 1024;
type OpenedHandle = (
    Arc<VirtioFsOpenHandle>,
    Option<(u32, usize)>,
    Option<FuseAttrReply>,
);

pub(in virtiofs) fn read_cached(
    pages: &crate::vm::page_cache::PageCache,
    size: usize,
    offset: usize,
    writers: &mut [VmWriter],
) -> Result<usize> {
    read_segments(writers, |done, writer| {
        let start = offset + done;
        let len = writer.avail().min(size.saturating_sub(start));
        if len == 0 {
            return Ok(0);
        }
        let mut dst = writer.clone_exclusive();
        dst.limit(len);
        let result = pages.read(start, &mut dst);
        let copied = len - dst.avail();
        if copied == 0 {
            result?;
        }
        writer.skip(copied);
        Ok(copied)
    })
}

impl VirtioFsInode {
    /// Reads file data through the page cache.
    pub(in virtiofs) fn cached_read_at(
        &self,
        offset: usize,
        writers: &mut [VmWriter],
        fh: FuseFileHandle,
    ) -> Result<usize> {
        self.revalidate_data(fh)?;
        self.read_inode_pages(offset, writers)
    }

    pub(in virtiofs) fn read_inode_pages(
        &self,
        offset: usize,
        writers: &mut [VmWriter],
    ) -> Result<usize> {
        // Keep mmap and its later reads on the same VMO. Before the first
        // mapping a scan can read immutable objects without populating one.
        if self.image_vmo.get().is_none()
            && self
                .fs_ref()
                .image()
                .is_some_and(|image| image.unpacked_oci())
        {
            return read_segments(writers, |done, writer| {
                self.read_oci(offset.checked_add(done).ok_or(Errno::EOVERFLOW)?, writer)
            });
        }
        let mut inner = self.inner.read();
        if inner.page_cache().is_none() {
            drop(inner);
            self.ensure_page_cache(&mut self.inner.write())?;
            inner = self.inner.read();
        }
        let page_cache = inner.page_cache().unwrap();
        read_cached(page_cache, self.size(), offset, writers)
    }

    fn read_oci(&self, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        let len = writer.avail().min(self.size().saturating_sub(offset));
        if len == 0 {
            return Ok(0);
        }
        let fs = self.fs_ref();
        let session = fs.session();
        let limit = session.max_read() as usize;
        if limit == 0 {
            return_errno!(Errno::EIO);
        }
        let end = offset + len;
        let scope = || {
            session
                .read_index_scope()
                .map(|(_, (uid, gid, _))| (uid, gid))
        };
        let key = (end <= 4 * PAGE_SIZE).then(scope).flatten();
        if let Some(key) = key
            && let Some(bytes) = fs.prefixes.find(self, key, end)
            && scope() == Some(key)
        {
            return match VmReader::from(&bytes[offset..end]).read_fallible(writer) {
                Ok(n) | Err((_, n)) if n != 0 => Ok(n),
                Err((err, _)) => Err(err.into()),
                Ok(_) => Ok(0),
            };
        }
        let fh = FuseFileHandle::new(super::super::image_index::OBJECT_READ_HANDLE);
        let mut done = 0;
        while done < len {
            let n = (len - done).min(limit);
            let result = (|| -> Result<usize> {
                let buf = session.alloc_read_buf(n)?;
                let req = ReadReq::new(fh, (offset + done) as u64, n as u32, 0);
                if session.read(self.nodeid(), req, buf.clone())? != n {
                    return_errno!(Errno::EIO);
                }
                if offset == 0
                    && n == len
                    && let Some(key) = key
                    && scope() == Some(key)
                    && osdk_frame_allocator::load_total_free_size() > crate::vm::mem_total() / 16
                    && let Some(inode) = self.weak_self.upgrade()
                {
                    let mut bytes = Vec::new();
                    if bytes.try_reserve_exact(n).is_ok() {
                        bytes.resize(n, 0);
                        buf.reader()?
                            .limit(n)
                            .read(&mut VmWriter::from(bytes.as_mut_slice()));
                        fs.prefixes.insert(&inode, key, bytes);
                    }
                }
                let before = writer.avail();
                let mut reader = buf.reader()?;
                if let Err((err, _)) = reader.limit(n).read_fallible(writer)
                    && before == writer.avail()
                {
                    return Err(err.into());
                }
                Ok(before - writer.avail())
            })();
            match result {
                Ok(copied) if copied == n => done += n,
                Ok(copied) => return Ok(done + copied),
                Err(_) if done != 0 => break,
                Err(err) => return Err(err),
            }
        }
        Ok(done)
    }

    /// Reads file data directly from the server.
    pub(in virtiofs) fn direct_read_at(
        &self,
        offset: usize,
        writer: &mut VmWriter,
        fh: FuseFileHandle,
        flags: u32,
    ) -> Result<usize> {
        let _inner = self.inner.read();

        // FIXME: A direct read must observe writes already staged in the page cache.
        // With the current write-through policy, this usually has no dirty pages to
        // submit, but it is still required for future write-back semantics.

        let fs = self.fs_ref();
        let session = fs.session();
        let limit = session.max_read() as usize;
        let requested = writer.avail();
        while writer.avail() != 0 {
            let done = requested - writer.avail();
            let len = writer.avail().min(limit);
            let result = (|| -> Result<usize> {
                let pos = offset.checked_add(done).ok_or(Errno::EOVERFLOW)?;
                let buf = session.alloc_read_buf(len)?;
                let copied = session.read(
                    self.nodeid(),
                    ReadReq::new(fh, pos as u64, len as u32, flags),
                    buf.clone(),
                )?;
                let mut reader = buf.reader()?;
                reader.limit(copied);
                reader
                    .read_fallible(writer)
                    .map_err(|(err, _)| Error::from(err))
            })();
            match result {
                Ok(n) if n == len => continue,
                Ok(_) => break,
                Err(_) if writer.avail() != requested => break,
                Err(err) => return Err(err),
            }
        }
        Ok(requested - writer.avail())
    }

    /// Write the caller's exact range unless external VMO users require page writeback.
    pub(in virtiofs) fn cached_write_at(
        &self,
        write_offset: WriteOffset,
        reader: &mut VmReader,
        fh: FuseFileHandle,
        flags: u32,
    ) -> Result<usize> {
        let write_len = reader.remain();
        if write_len == 0 {
            return Ok(0);
        }

        let mut inner = self.inner.write();
        let Some(page_cache) = inner.writeback_cache() else {
            return self.direct_write_locked(&mut inner, write_offset, reader, fh, flags);
        };
        let offset = self.resolve_write_offset(write_offset);
        let requested_end = offset
            .checked_add(write_len)
            .ok_or_else(|| Error::with_message(Errno::EOVERFLOW, "virtiofs write size overflow"))?;

        let old_size = self.size();
        if requested_end > old_size {
            // Extend the visible EOF before growing the page cache.
            self.set_size(requested_end);
            page_cache
                .resize(requested_end, old_size)
                .expect("expanding the page cache should not fail");
        }

        let mut write_through_page_cache = || -> Result<()> {
            page_cache.write(offset, reader).map_err(Error::from)?;
            page_cache.flush_range(offset..requested_end)
        };

        if let Err(err) = write_through_page_cache() {
            if requested_end > old_size {
                // Roll back in truncate order: shrink the page cache before
                // restoring the old visible EOF.
                page_cache.resize(old_size, requested_end)?;
                self.set_size(old_size);
            }
            return Err(err);
        }

        let new_size = self.size().max(requested_end);
        let attr_version = self.fs_ref().session().bump_attr_version();

        inner.commit_local_write(new_size, attr_version);

        Ok(write_len)
    }

    pub(in virtiofs) fn allocate(
        &self,
        fh: FuseFileHandle,
        offset: usize,
        len: usize,
        keep_size: bool,
    ) -> Result<()> {
        let fs = self.fs_ref();
        if fs.wal_stage().is_some() {
            return_errno!(Errno::EOPNOTSUPP);
        }
        let end = offset.checked_add(len).ok_or(Errno::EFBIG)?;
        let mut inner = self.inner.write();
        let op = FallocateOperation::new(fh, offset as u64, len as u64, keep_size);
        if let Err(error) = fs.session().do_fuse_op(self.nodeid(), op) {
            let error = Error::from(error);
            if error.error() == Errno::ENOSYS {
                return_errno!(Errno::EOPNOTSUPP);
            }
            return Err(error);
        }
        let old_size = self.size();
        let size = if keep_size {
            old_size
        } else {
            old_size.max(end)
        };
        if size > old_size
            && let Some(cache) = inner.page_cache_mut()
        {
            cache.resize_from_backing(size, old_size)?;
        }
        inner.commit_local_write(size, fs.session().bump_attr_version());
        self.set_size(size);
        Ok(())
    }

    /// Writes file data directly to the server.
    pub(in virtiofs) fn direct_write_at(
        &self,
        write_offset: WriteOffset,
        reader: &mut VmReader,
        fh: FuseFileHandle,
        flags: u32,
    ) -> Result<usize> {
        let mut inner = self.inner.write();
        self.direct_write_locked(&mut inner, write_offset, reader, fh, flags)
    }

    fn direct_write_locked(
        &self,
        inner: &mut InodeInner,
        write_offset: WriteOffset,
        reader: &mut VmReader,
        fh: FuseFileHandle,
        flags: u32,
    ) -> Result<usize> {
        let write_len = reader.remain();
        let offset = self.resolve_write_offset(write_offset);
        let write_end = offset
            .checked_add(write_len)
            .ok_or_else(|| Error::with_message(Errno::EOVERFLOW, "virtiofs write size overflow"))?;

        if let Some(cache) = &mut inner.page_cache
            && offset < cache.pages.size()
        {
            // A private clean slot can be refilled without an RCU grace period per write.
            let index = offset / PAGE_SIZE;
            let reset = !cache.exposed
                && write_len != 0
                && index == (write_end - 1) / PAGE_SIZE
                && cache.pages.invalidate_private_page(index);
            if !reset {
                cache.invalidate(offset..write_end)?;
            }
        }

        let written = self.do_direct_write(offset, reader, fh, flags)?;
        if written == 0 {
            return Ok(0);
        }

        let new_size = offset
            .checked_add(written)
            .ok_or_else(|| Error::with_message(Errno::EOVERFLOW, "virtiofs write size overflow"))?;

        let old_size = self.size();
        let new_size = old_size.max(new_size);
        if new_size > old_size
            && let Some(cache) = inner.page_cache_mut()
        {
            cache.resize_from_backing(new_size, old_size)?;
        }
        let attr_version = self.fs_ref().session().bump_attr_version();
        inner.commit_local_write(new_size, attr_version);
        self.set_size(new_size);

        Ok(written)
    }

    fn resolve_write_offset(&self, write_offset: WriteOffset) -> usize {
        match write_offset {
            WriteOffset::Absolute(offset) => offset,
            WriteOffset::Append => self.size(),
        }
    }

    fn open_handle(
        &self,
        access_mode: AccessMode,
        status_flags: StatusFlags,
        release_flags: ReleaseFlags,
        opener: Option<(u32, u32, u32)>,
        request_attributes: bool,
    ) -> Result<OpenedHandle> {
        let fs = self.fs_ref();
        let flags = access_mode as u32 | status_flags.bits();
        let extended = fs
            .session()
            .negotiated_flags2()
            .contains(FuseInitFlags2::PVISOR_DATA_OBJECT);
        let operation = OpenOperation::new(OpenReq::new(flags), extended);
        let request_attributes = request_attributes
            && access_mode == AccessMode::O_RDONLY
            && extended
            && fs
                .session()
                .negotiated_flags2()
                .contains(FuseInitFlags2::PVISOR_OPEN_ATTR);
        let operation = if request_attributes {
            operation.with_attributes()
        } else {
            operation
        };
        let (open_out, size, attributes) = if let Some(credentials) = opener {
            fs.session()
                .open_as(self.nodeid(), operation, credentials)?
        } else {
            fs.session().do_fuse_op(self.nodeid(), operation)?
        };
        let handle = VirtioFsOpenHandle::new(
            open_out.fh(),
            self.nodeid(),
            access_mode,
            status_flags,
            open_out.open_flags(),
            self.fs.clone(),
            ReleaseOptions::new(ReleaseKind::File, release_flags),
        );
        let object = open_out.data_object(size)?;
        if attributes.is_some() && (!request_attributes || object.is_some()) {
            return_errno_with_message!(Errno::EIO, "unexpected attributes on open");
        }
        if object.is_some()
            && (access_mode != AccessMode::O_RDONLY
                || status_flags.intersects(StatusFlags::O_DIRECT | StatusFlags::O_PATH))
        {
            return_errno_with_message!(Errno::EIO, "unexpected immutable object on open");
        }
        Ok((handle, object, attributes))
    }

    pub(super) fn open_transient_handle(
        &self,
        access_mode: AccessMode,
    ) -> Result<Arc<VirtioFsOpenHandle>> {
        self.open_io_handle(access_mode, StatusFlags::empty())
    }

    pub(in virtiofs) fn open_io_handle(
        &self,
        access_mode: AccessMode,
        flags: StatusFlags,
    ) -> Result<Arc<VirtioFsOpenHandle>> {
        self.open_handle(access_mode, flags, ReleaseFlags::empty(), None, false)
            .map(|(handle, _, _)| handle)
    }

    fn do_direct_write(
        &self,
        offset: usize,
        reader: &mut VmReader,
        fh: FuseFileHandle,
        flags: u32,
    ) -> Result<usize> {
        let fs = self.fs_ref();
        let max_write = fs.session().max_write() as usize;
        let mut total_written = 0usize;

        // `FUSE_WRITE` replies carry the accepted byte count. Submit and wait
        // for one chunk at a time. Once any bytes are accepted, a later error
        // is reported as a successful partial write.
        while reader.has_remain() {
            let write_size = reader.remain().min(max_write);
            let data_buf = match fs.session().alloc_write_buf(write_size) {
                Ok(data_buf) => data_buf,
                Err(_) if total_written > 0 => return Ok(total_written),
                Err(err) => return Err(err.into()),
            };

            let mut segment_writer = data_buf.writer().unwrap();
            let mut request_reader = reader.clone();
            request_reader.limit(write_size);
            if let Err((err, _)) = segment_writer.write_fallible(&mut request_reader) {
                if total_written > 0 {
                    return Ok(total_written);
                }

                return Err(err.into());
            }

            let request_offset = match offset.checked_add(total_written) {
                Some(request_offset) => request_offset,
                None if total_written > 0 => return Ok(total_written),
                None => {
                    return Err(Error::with_message(
                        Errno::EOVERFLOW,
                        "virtiofs write offset overflow",
                    ));
                }
            };
            let ret = fs
                .session()
                .write(
                    self.nodeid(),
                    WriteReq::new(
                        fh,
                        request_offset as u64,
                        write_size as u32,
                        flags,
                        WriteFlags::empty(),
                    ),
                    data_buf,
                )
                .map_err(Error::from);

            let written = match ret {
                Ok(written) => written,
                Err(_) if total_written > 0 => return Ok(total_written),
                Err(err) => return Err(err),
            };

            if written > write_size {
                if total_written > 0 {
                    return Ok(total_written);
                }

                return_errno_with_message!(Errno::EIO, "virtiofs write response is too large");
            }
            if written == 0 {
                break;
            }

            let Some(new_total_written) = total_written.checked_add(written) else {
                return Ok(total_written);
            };
            reader.skip(written);
            total_written = new_total_written;
            if written < write_size {
                break;
            }
        }

        Ok(total_written)
    }

    pub(super) fn open_file(
        &self,
        access_mode: AccessMode,
        status_flags: StatusFlags,
    ) -> Result<Box<dyn PerOpenFileOps>> {
        let inode = self
            .weak_self
            .upgrade()
            .ok_or_else(|| Error::with_message(Errno::EIO, "virtiofs inode is unavailable"))?;
        let fs = self.fs_ref();
        if let Some(stage) = fs.wal_stage() {
            let file = self.open_bound(inode, AccessMode::O_RDONLY, StatusFlags::empty(), None)?;
            let stage = stage.lock();
            if stage.can_write_baseline(self.ino()) {
                let (_, pages) = stage.baseline_pages(self)?;
                drop(stage);
                pages.lock().bind(&file.open_handle);
            }
            return Ok(Box::new(file));
        }
        let opener = if access_mode == AccessMode::O_RDONLY && status_flags.is_empty() {
            self.fs_ref().session().immutable_open_credentials()
        } else {
            None
        };
        if let Some(credentials) = opener
            && *self.readonly_open_proof.lock() == Some(credentials)
        {
            return Ok(Box::new(LazyReadOnlyFile::new(inode, credentials)));
        }
        let file = self.open_bound(inode, access_mode, status_flags, None)?;
        if let Some(credentials) = opener
            && file.supports_lazy_open()
        {
            *self.readonly_open_proof.lock() = Some(credentials);
        }
        Ok(Box::new(file))
    }

    pub(in virtiofs) fn bind_readonly(
        self: &Arc<Self>,
        opener: (u32, u32, u32),
    ) -> Result<VirtioFsFile> {
        self.open_bound(
            self.clone(),
            AccessMode::O_RDONLY,
            StatusFlags::empty(),
            Some(opener),
        )
    }

    fn open_bound(
        &self,
        inode: Arc<Self>,
        access_mode: AccessMode,
        status_flags: StatusFlags,
        opener: Option<(u32, u32, u32)>,
    ) -> Result<VirtioFsFile> {
        let attr_version = self.fs_ref().session().snapshot_attr_version();
        let (open_handle, receipt, attributes) = self.open_handle(
            access_mode,
            status_flags,
            ReleaseFlags::RELEASE_FLUSH,
            opener,
            true,
        )?;
        if let Some(receipt) = receipt {
            let fs = self.fs_ref();
            let object = fs
                .lower_objects()
                .lock()
                .bind(receipt, fs.session(), &open_handle)?;
            return Ok(VirtioFsFile::new(
                inode,
                open_handle,
                CachePolicy::Lower(object),
            ));
        }
        let cache_policy = if !status_flags.contains(StatusFlags::O_DIRECT)
            && !open_handle
                .open_flags()
                .contains(FuseOpenFlags::FOPEN_DIRECT_IO)
        {
            if access_mode == AccessMode::O_RDONLY
                && self
                    .fs_ref()
                    .session()
                    .immutable_open_credentials()
                    .is_some()
            {
                CachePolicy::Immutable
            } else {
                CachePolicy::Cached
            }
        } else {
            CachePolicy::Direct
        };
        if !open_handle
            .open_flags()
            .contains(FuseOpenFlags::FOPEN_KEEP_CACHE)
        {
            self.invalidate_whole_page_cache()?;
            let fs = self.fs_ref();
            if fs.wal_stage().is_none()
                && fs
                    .session()
                    .negotiated_flags2()
                    .contains(FuseInitFlags2::PVISOR_DATA_OBJECT)
            {
                let accepted = match attributes {
                    Some(attrs) => self
                        .commit_attr_reply(attrs, attr_version, StaleAttrAction::Open)?
                        .is_some(),
                    None => false,
                };
                if !accepted {
                    // Fallback OPEN can bind a different layer before the lookup TTL expires.
                    self.refresh_attr(Some(open_handle.fh()))?;
                }
            }
        }

        // Cache the open handle for later page cache I/O.
        if matches!(cache_policy, CachePolicy::Cached | CachePolicy::Immutable) {
            self.open_handles.insert(&open_handle);
        }

        Ok(VirtioFsFile::new(inode, open_handle, cache_policy))
    }

    pub(super) fn open_directory(
        &self,
        access_mode: AccessMode,
        status_flags: StatusFlags,
    ) -> Result<Box<dyn PerOpenFileOps>> {
        let inode = self
            .weak_self
            .upgrade()
            .ok_or_else(|| Error::with_message(Errno::EIO, "virtiofs inode is unavailable"))?;
        let open_handle = self.open_directory_handle(access_mode, status_flags)?;
        Ok(Box::new(VirtioFsDir::new(inode, open_handle)))
    }

    pub(in crate::fs::fs_impls::virtiofs) fn open_directory_handle(
        &self,
        access_mode: AccessMode,
        status_flags: StatusFlags,
    ) -> Result<Arc<VirtioFsOpenHandle>> {
        let fs = self.fs_ref();

        let open_out = fs
            .session()
            .do_fuse_op(self.nodeid(), OpendirOperation::new(OpenReq::new(0)))?;
        Ok(VirtioFsOpenHandle::new(
            open_out.fh(),
            self.nodeid(),
            access_mode,
            status_flags,
            open_out.open_flags(),
            self.fs.clone(),
            ReleaseOptions::new(ReleaseKind::Directory, ReleaseFlags::empty()),
        ))
    }

    /// Commits an `EntryReply` reply for this cached inode.
    ///
    /// `EntryReply` replies carry both attributes and one new lookup reference.
    /// Updating the two together keeps the client-side `nlookup` mirror in sync
    /// with the server-side count.
    pub(super) fn commit_entry_reply(
        &self,
        entry_reply: &EntryReply,
        request_attr_version: AttrVersion,
        stale_action: StaleAttrAction,
    ) -> Result<Option<Metadata>> {
        debug_assert_eq!(entry_reply.nodeid(), self.nodeid());
        self.lookup_count.acquire();

        self.commit_attr_reply(
            FuseAttrReply::from(entry_reply),
            request_attr_version,
            stale_action,
        )
    }

    /// Reads directory entries and expires this directory's attribute cache.
    ///
    /// `READDIR` does not return a complete attribute reply for the directory,
    /// but successful directory reads may observe server-side changes. Expiring
    /// attributes forces later metadata-sensitive operations to revalidate.
    pub(in virtiofs) fn readdir(
        &self,
        handle: &VirtioFsOpenHandle,
        offset: usize,
        visitor: &mut dyn DirentVisitor,
        request_eof: bool,
    ) -> Result<(usize, bool)> {
        let fs = self.fs_ref();
        let session = fs.session();
        let size = visitor
            .remaining_bytes()
            .unwrap_or(PAGE_SIZE)
            .clamp(PAGE_SIZE, MAX_READDIR_BYTES);
        let plus_entries = if session.supports_image_read()
            && session
                .negotiated_flags()
                .contains(FuseInitFlags::DO_READDIRPLUS)
            && handle.open_flags().contains(FuseOpenFlags::FOPEN_CACHE_DIR)
        {
            match self.read_image_entries(handle.fh(), handle.file_flags(), offset, request_eof) {
                Ok(entries) => Some(entries),
                Err(err) if matches!(err.error(), Errno::ENOMEM | Errno::ENOSYS) => None,
                Err(err) => return Err(err),
            }
        } else {
            None
        };
        let (entries, complete) = if let Some(page) = plus_entries {
            page
        } else {
            let (data_buf, size) = match session.alloc_read_buf(size) {
                Ok(buf) => (buf, size),
                Err(_) if size > PAGE_SIZE => (session.alloc_read_buf(PAGE_SIZE)?, PAGE_SIZE),
                Err(err) => return Err(err.into()),
            };
            let entries = session.readdir(
                self.nodeid(),
                ReadReq::new(handle.fh(), offset as u64, size as u32, handle.file_flags()),
                data_buf,
            )?;
            let complete = entries.is_empty();
            (entries, complete)
        };

        let page = Self::visit_dir_page(entries, offset, visitor, complete)?;
        self.expire_attr_cache();
        Ok(page)
    }

    pub(super) fn read_image_dir_to_end(&self, visitor: &mut dyn DirentVisitor) -> Result<()> {
        let fs = self.fs_ref();
        let can_read_image = fs
            .session()
            .negotiated_flags()
            .contains(FuseInitFlags::DO_READDIRPLUS);
        let fh = FuseFileHandle::new(0);
        let mut handle = None;
        read_dir_to_end(|offset| {
            if can_read_image && handle.is_none() {
                match self.read_image_entries(fh, 0, offset, true) {
                    Ok((entries, complete)) => {
                        return Self::visit_dir_page(entries, offset, visitor, complete);
                    }
                    // A handle may use a different cookie sequence for the same directory.
                    Err(err)
                        if offset == 0
                            && matches!(
                                err.error(),
                                Errno::ENOMEM | Errno::ENOSYS | Errno::EBADF
                            ) => {}
                    Err(err) => return Err(err),
                }
            }
            let open = match handle {
                Some(ref open) => open,
                None => handle.insert(self.open_directory_for_read()?),
            };
            self.readdir(open, offset, visitor, true)
        })
    }

    fn visit_dir_page(
        entries: Vec<FuseDirEntry>,
        offset: usize,
        visitor: &mut dyn DirentVisitor,
        complete: bool,
    ) -> Result<(usize, bool)> {
        let mut next = offset;
        let mut records = entries.iter().map(|entry| {
            let cookie = entry.offset().get() as usize;
            DirentRef {
                name: entry.name(),
                ino: entry.ino(),
                type_: entry.type_().into(),
                offset: cookie,
                resume: cookie,
            }
        });
        let consumed = match visitor.visit_batch(&mut records, &mut next) {
            Ok(()) => true,
            Err(err) if next == offset => return Err(err),
            Err(_) => false,
        };
        // The existing VFS directory cursor expects an offset delta.
        let advance = next
            .checked_sub(offset)
            .ok_or_else(|| Error::new(Errno::EIO))?;
        Ok((advance, complete && consumed))
    }

    fn read_image_entries(
        &self,
        fh: FuseFileHandle,
        flags: u32,
        offset: usize,
        request_eof: bool,
    ) -> Result<(Vec<FuseDirEntry>, bool)> {
        let fs = self.fs_ref();
        let session = fs.session();
        let started = MonotonicCoarseClock::get().read_time();
        let version = session.snapshot_attr_version();
        let request = ReadReq::new(fh, offset as u64, MAX_READDIR_BYTES as u32, flags);
        let page = if request_eof {
            session.do_fuse_op(self.nodeid(), ReaddirplusOperation::with_eof(request))?
        } else {
            session.do_fuse_op(self.nodeid(), ReaddirplusOperation::new(request))?
        };
        let mut previous = offset as u64;
        let entries = page
            .valid
            .then(|| {
                page.records
                    .iter()
                    .map(|record| {
                        let dirent = record.dirent?;
                        let name = record.name.as_ref()?;
                        if dirent.off() <= previous {
                            return None;
                        }
                        previous = dirent.off();
                        Some(FuseDirEntry::new(
                            dirent.ino(),
                            DirOffset::new(dirent.off()),
                            DirentType::try_from(dirent.typ()).unwrap_or(DirentType::Unknown),
                            name.clone(),
                        ))
                    })
                    .collect::<Option<Vec<_>>>()
            })
            .flatten();
        fs.dir_index().cache_image_page(
            self.nodeid(),
            page.records,
            version,
            started,
            entries.is_some(),
        );
        entries
            .map(|entries| (entries, page.complete))
            .ok_or_else(|| Error::new(Errno::EIO))
    }

    /// Sets one inode timestamp through `SETATTR`.
    ///
    /// Calls this from VFS timestamp setters whose trait signature cannot
    /// return an error. Failures are logged and the cached metadata is left to be
    /// repaired by a later revalidation.
    pub(super) fn set_time(&self, field: TimeField, time: Duration) {
        if self.fs_ref().wal_stage().is_some() {
            return;
        }
        let setattr_req = match field {
            TimeField::Access => SetattrReq::new(SetattrValid::empty())
                .set_atime(time.as_secs(), time.subsec_nanos()),
            TimeField::Modify => SetattrReq::new(SetattrValid::empty())
                .set_mtime(time.as_secs(), time.subsec_nanos()),
            TimeField::Change => SetattrReq::new(SetattrValid::empty())
                .set_ctime(time.as_secs(), time.subsec_nanos()),
        };
        if let Err(err) = self.setattr(setattr_req) {
            warn!(
                "virtiofs set_time failed for inode {}: {:?}",
                self.nodeid().as_u64(),
                err
            );
        }
    }

    /// Applies a FUSE `SETATTR` request and commits its returned attributes.
    ///
    /// If the reply loses the attr-version race, only fields selected by the
    /// request's `SetattrValid` mask remain safe to merge into cached metadata.
    pub(super) fn setattr(&self, setattr_req: SetattrReq) -> Result<()> {
        if self.fs_ref().wal_stage().is_some() {
            return_errno!(Errno::EROFS);
        }
        let fs = self.fs_ref();
        let request_attr_version = fs.session().snapshot_attr_version();
        let valid = setattr_req.valid();
        let attr_reply = fs
            .session()
            .do_fuse_op(self.nodeid(), SetattrOperation::new(setattr_req))?;

        self.commit_attr_reply(
            attr_reply,
            request_attr_version,
            StaleAttrAction::MergeSetattr(valid),
        )?;

        Ok(())
    }

    /// Revalidates a cached directory entry with `LOOKUP`.
    ///
    /// The entry TTL and attribute TTL are independent caches. A successful
    /// revalidation refreshes the dentry deadline and commits the returned
    /// attributes as an observation, so a stale attribute reply is discarded.
    pub(super) fn revalidate_lookup(
        &self,
        parent_nodeid: aster_fuse::FuseNodeId,
        name: &str,
    ) -> Result<Option<Metadata>> {
        let now = MonotonicCoarseClock::get().read_time();
        if now < *self.entry_valid_until.lock() {
            return Ok(None);
        }

        let old_nodeid = self.nodeid();
        let fs = self.fs_ref();
        if let Some(attr) =
            fs.dir_index()
                .observe(parent_nodeid, name, old_nodeid, self.generation())
        {
            return Ok(Some(metadata_from_attr(attr, fs.container_device_id())));
        }
        let (lookup_reply, request_attr_version) = fs.dir_index().lookup(parent_nodeid, name)?;

        if lookup_reply.nodeid().as_u64() == 0 {
            return_errno!(Errno::ENOENT);
        }
        if lookup_reply.nodeid() != old_nodeid || lookup_reply.generation() != self.generation() {
            if let Err(err) = fs.session().forget(lookup_reply.nodeid(), 1) {
                warn!(
                    "virtiofs forget failed for stale lookup inode {}: {:?}",
                    lookup_reply.nodeid().as_u64(),
                    err
                );
            }
            return_errno_with_message!(Errno::ESTALE, "virtiofs stale dentry after revalidate");
        }

        self.update_from_entry_reply(&lookup_reply, request_attr_version)
    }

    /// A pinned lower handle's attributes must not be committed to the merged inode.
    pub(in virtiofs) fn handle_metadata(&self, fh: FuseFileHandle) -> Result<Metadata> {
        let fs = self.fs_ref();
        let reply = fs.session().do_fuse_op(
            self.nodeid(),
            GetattrOperation::new(GetattrReq::new(GetattrFlags::GETATTR_FH, fh)),
        )?;
        Ok(metadata_from_attr(reply.attr(), fs.container_device_id()))
    }

    /// A private data grant can outlive the attribute TTL. A mutation, including
    /// an OPEN that might truncate, requires a new observation before reuse.
    pub(in virtiofs) fn revalidate_data(&self, fh: FuseFileHandle) -> Result<()> {
        let fs = self.fs_ref();
        if fs.wal_stage().is_some() {
            return Ok(());
        }
        let inner = self.inner.read();
        let epoch = fs
            .session()
            .private_data_epoch()
            .filter(|_| !inner.page_cache.as_ref().is_some_and(|cache| cache.exposed));
        if epoch.is_some() && epoch == inner.data_epoch {
            return Ok(());
        }
        // Preserve ordinary TTL hits, but never renew a revoked grant from a TTL.
        if inner.data_epoch.is_none()
            && inner.is_attr_valid(MonotonicCoarseClock::get().read_time())
        {
            return Ok(());
        }
        drop(inner);
        let action = epoch.map_or(StaleAttrAction::Discard, StaleAttrAction::ValidateData);
        self.fetch_attr(Some(fh), action)
    }

    /// Refreshes cached attributes when their server TTL has expired.
    ///
    /// Calls this before operations that depend on a current size or on
    /// page-cache coherency, such as reads, `O_APPEND` writes, and `SEEK_END`.
    /// It is a cheap no-op while the cached attributes are still valid. When a
    /// refresh is needed, the supplied FUSE file handle is passed to `GETATTR`
    /// so the server may return handle-specific attributes.
    pub(in virtiofs) fn revalidate_attr(&self, fh: Option<FuseFileHandle>) -> Result<()> {
        if self.fs_ref().wal_stage().is_some() {
            return Ok(());
        }
        let now = MonotonicCoarseClock::get().read_time();
        if self.inner.read().is_attr_valid(now) {
            return Ok(());
        }

        self.refresh_attr(fh)
    }

    fn refresh_attr(&self, fh: Option<FuseFileHandle>) -> Result<()> {
        self.fetch_attr(fh, StaleAttrAction::Discard)
    }

    fn fetch_attr(&self, fh: Option<FuseFileHandle>, action: StaleAttrAction) -> Result<()> {
        let fs = self.fs_ref();
        let request_attr_version = fs.session().snapshot_attr_version();
        let getattr_req = match fh {
            Some(fh) => GetattrReq::new(GetattrFlags::GETATTR_FH, fh),
            None => GetattrReq::new(GetattrFlags::empty(), FuseFileHandle::new(0)),
        };
        let attr_reply = fs
            .session()
            .do_fuse_op(self.nodeid(), GetattrOperation::new(getattr_req))?;

        self.commit_attr_reply(attr_reply, request_attr_version, action)?;

        Ok(())
    }
}

impl Drop for VirtioFsInode {
    // FUSE forgets must run outside Drop: the session may sleep and
    // may need VFS locks; defer to the work queue.
    fn drop(&mut self) {
        if let Some(fs) = self.fs.upgrade() {
            if self.inner.get_mut().writeback_cache().is_some()
                && fs.image().is_none()
                && fs.wal_stage().is_none()
            {
                fs.inode_cache().untrack_writeback(&self.weak_self);
            }
            fs.remove_inode_from_cache(self);
            if fs.image().is_none() {
                fs.defer_forget(self.nodeid(), self.lookup_count.drain());
            }
        }
    }
}
