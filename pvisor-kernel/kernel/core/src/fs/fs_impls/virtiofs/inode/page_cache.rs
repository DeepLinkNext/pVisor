// SPDX-License-Identifier: MPL-2.0

//! Page cache backend implementation for `VirtioFsInode`.

use core::ops::Deref;

use aster_fuse::{
    FuseCompletion, FuseFileHandle, FuseNodeId, ReadReq, WriteFlags, WriteReq,
    ops::read::{ImageRead, MAX_IMAGE_BATCH_FILES},
};
use aster_virtio::device::filesystem::{
    device::{FuseSession, MAX_READ_DATA_PAGES_PER_REQUEST, MAX_WRITE_DATA_PAGES_PER_REQUEST},
    pool::{FuseReplyBuf, FuseReplyBufs, FuseRequestBuf, FuseRequestBufs},
};
use io_util::batch::IoBatch;
use ostd::mm::{HasPaddr, Segment, io::util::HasVmReaderWriter};
use smallvec::SmallVec;

use super::{
    super::{image_index::CachedImagePage, open_handle::VirtioFsOpenHandle},
    VirtioFsInode,
};
use crate::{
    fs::file::AccessMode,
    prelude::*,
    process::posix_thread::AsPosixThread,
    vm::page_cache::{CachePage, CachePageExt, LockedCachePage, PageCacheBackend, PageRun},
};

#[derive(Clone)]
enum PageReadSource {
    Image,
    MappedImage,
    Open(Arc<VirtioFsOpenHandle>),
}

fn fill_packed_page(bytes: &[u8], index: usize, page: LockedCachePage) {
    let start = index * PAGE_SIZE;
    let end = (start + PAGE_SIZE).min(bytes.len());
    let mut writer = page.writer();
    writer.write(&mut VmReader::from(&bytes[start..end]));
    writer.fill_zeros(PAGE_SIZE - (end - start));
    page.set_up_to_date();
}

impl PageReadSource {
    fn request(&self, offset: usize, size: usize) -> ReadReq {
        let (fh, flags) = match self {
            Self::Image => (FuseFileHandle::new(0), 0),
            Self::MappedImage => (
                FuseFileHandle::new(super::super::image_index::OBJECT_READ_HANDLE),
                0,
            ),
            Self::Open(handle) => (handle.fh(), handle.file_flags()),
        };
        ReadReq::new(fh, offset as u64, size as u32, flags)
    }
}

impl PageCacheBackend for VirtioFsInode {
    fn read_page_async(
        &self,
        idx: usize,
        locked_page: LockedCachePage,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        validate_page_range(idx, 1, self.size())?;
        self.remember_read_pages(idx, core::iter::once(&locked_page))?;
        if let Some(file) = self.packed_image_file()? {
            fill_packed_page(file.bytes(), idx, locked_page);
            return Ok(());
        }

        let handle = self.page_read_source()?;
        let nodeid = self.nodeid();
        let session = self.fs_ref().session().clone();
        let read_offset = idx * PAGE_SIZE;
        let mut chunk = ReadChunk::with_capacity(1);
        chunk.push(locked_page)?;
        let read_req = handle.request(read_offset, PAGE_SIZE);
        submit_read_chunk(&session, nodeid, handle, read_req, chunk, io_batch)
    }

    fn read_pages_async(&self, mut pages: PageRun<'_>, io_batch: &mut IoBatch) -> Result<()> {
        let start_idx = pages.start_idx();
        validate_page_range(start_idx, pages.len(), self.size())?;
        if self.packed.is_some() {
            while pages.len() != 0 {
                let first = pages.start_idx();
                let mut batch = SmallVec::<[_; 16]>::new();
                batch.extend((&mut pages).take(batch.inline_size()));
                self.remember_read_pages(first, batch.iter())?;
                let file = self.packed_image_file()?.ok_or(Errno::EIO)?;
                for (offset, page) in batch.into_iter().enumerate() {
                    fill_packed_page(file.bytes(), first + offset, page);
                }
            }
            return Ok(());
        }

        let handle = self.page_read_source()?;
        let nodeid = self.nodeid();
        let session = self.fs_ref().session().clone();

        // Split the page run into device-limited request chunks, each issued
        // as its own FUSE_READ.
        while pages.len() > 0 {
            let chunk_len = pages.len().min(MAX_READ_DATA_PAGES_PER_REQUEST);
            let chunk_start = pages.start_idx();
            let read_offset = chunk_start * PAGE_SIZE;
            let read_len = chunk_len * PAGE_SIZE;
            let mut chunk = ReadChunk::with_capacity(chunk_len);

            for locked_page in (&mut pages).take(chunk_len) {
                chunk.push(locked_page)?;
            }

            self.remember_read_pages(chunk_start, chunk.pages.iter())?;
            let read_req = handle.request(read_offset, read_len);
            submit_read_chunk(&session, nodeid, handle.clone(), read_req, chunk, io_batch)?;
        }

        Ok(())
    }

    fn write_page_async(
        &self,
        idx: usize,
        locked_page: LockedCachePage,
        io_batch: &mut IoBatch,
    ) -> Result<()> {
        let file_size = self.size();
        validate_page_range(idx, 1, file_size)?;

        let handle = self.writable_page_handle()?;
        let nodeid = self.nodeid();
        let session = self.fs_ref().session().clone();
        let write_offset = idx * PAGE_SIZE;
        let prepared = prepare_write_page(write_offset, locked_page, file_size, &session)?;
        let chunk = WriteChunk::single(prepared);

        // FIXME: Page-cache I/O should use the current `InodeHandle` status
        // flags instead of the flags captured in the cached FUSE handle. The
        // page-cache backend currently receives only the inode, so it cannot
        // observe per-open status flag changes.
        submit_write_chunk(&session, nodeid, handle, write_offset, chunk, io_batch)
    }

    fn write_pages_async(&self, mut pages: PageRun<'_>, io_batch: &mut IoBatch) -> Result<()> {
        let file_size = self.size();
        let start_idx = pages.start_idx();
        validate_page_range(start_idx, pages.len(), file_size)?;

        let handle = self.writable_page_handle()?;
        let nodeid = self.nodeid();
        let session = self.fs_ref().session().clone();

        // Bound each FUSE_WRITE payload by the negotiated `max_write`
        let max_pages_by_write = (session.max_write() as usize / PAGE_SIZE).max(1);

        while pages.len() > 0 {
            let chunk_len = pages
                .len()
                .min(MAX_WRITE_DATA_PAGES_PER_REQUEST)
                .min(max_pages_by_write);
            let chunk_start = pages.start_idx();
            let chunk_offset = chunk_start * PAGE_SIZE;

            // Keep pages locked until every page in the chunk is prepared. If
            // preparation fails, dropping these guards unlocks the pages
            // without leaving any of them in writeback state.
            let mut chunk = WriteChunk::with_capacity(chunk_len);
            for (chunk_pos, locked_page) in (&mut pages).enumerate().take(chunk_len) {
                let page_idx = chunk_start + chunk_pos;
                let page_start = page_idx * PAGE_SIZE;
                let prepared = prepare_write_page(page_start, locked_page, file_size, &session)?;
                chunk.push_prepared(prepared);
            }

            // On submission failure, roll the current chunk's pages back so the
            // caller can re-dirty them; pages already submitted in earlier
            // chunks complete through `io_batch` on their own.
            submit_write_chunk(
                &session,
                nodeid,
                handle.clone(),
                chunk_offset,
                chunk,
                io_batch,
            )?;
        }

        Ok(())
    }
}

struct ReadChunk {
    pages: SmallVec<[LockedCachePage; 1]>,
    data_bufs: FuseReplyBufs,
}

impl ReadChunk {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            pages: SmallVec::with_capacity(capacity),
            data_bufs: SmallVec::with_capacity(capacity),
        }
    }

    fn push(&mut self, locked_page: LockedCachePage) -> Result<()> {
        let cache_page = locked_page.deref().clone();
        let data_buf = FuseReplyBuf::new_map(Segment::from(cache_page).into())?;
        self.pages.push(locked_page);
        self.data_bufs.push(data_buf);
        Ok(())
    }
}

struct WriteChunk {
    prepared_pages: SmallVec<[PreparedWritePage; 1]>,
    data_bufs: FuseRequestBufs,
    total_len: usize,
}

impl WriteChunk {
    fn single(prepared: PreparedWritePage) -> Self {
        let mut chunk = Self::with_capacity(1);
        chunk.push_prepared(prepared);
        chunk
    }

    fn with_capacity(capacity: usize) -> Self {
        Self {
            prepared_pages: SmallVec::with_capacity(capacity),
            data_bufs: SmallVec::with_capacity(capacity),
            total_len: 0,
        }
    }

    fn push_prepared(&mut self, prepared: PreparedWritePage) {
        self.total_len += prepared.writeback_len;
        self.prepared_pages.push(prepared);
    }

    fn start_writeback(self) -> (SmallVec<[CachePage; 1]>, FuseRequestBufs, usize) {
        let Self {
            prepared_pages,
            mut data_bufs,
            total_len,
        } = self;
        let mut pages = SmallVec::with_capacity(prepared_pages.len());
        for prepared in prepared_pages {
            let (page, data_buf) = prepared.start_writeback();
            pages.push(page);
            data_bufs.push(data_buf);
        }

        (pages, data_bufs, total_len)
    }
}

struct PreparedWritePage {
    writeback_len: usize,
    locked_page: LockedCachePage,
    data_buf: FuseRequestBuf,
}

impl PreparedWritePage {
    fn start_writeback(mut self) -> (CachePage, FuseRequestBuf) {
        self.locked_page.set_writing_back();

        (self.locked_page.unlock(), self.data_buf)
    }
}

impl VirtioFsInode {
    pub(in crate::fs::fs_impls::virtiofs) fn reclaim_read_page(
        (owner, idx, paddr): &(Weak<Self>, usize, usize),
    ) -> bool {
        let Some(inode) = owner.upgrade() else {
            return true;
        };
        // Buffered writes, truncate and invalidation take the write
        // lock. This may be our own read or fault, so never block.
        let Some(inner) = inode.inner.try_read() else {
            return false;
        };
        let Some(cache) = &inner.page_cache else {
            return true;
        };
        if cache.pages.as_vmo().reclaim_file_page(*idx, Some(*paddr)) {
            return true;
        }
        // An invalidated slot can still be waiting for a refill. Exclude readers
        // before removing it, and recheck exposure across the lock transition.
        if cache.exposed {
            return false;
        }
        drop(inner);
        let Some(inner) = inode.inner.try_write() else {
            return false;
        };
        inner.page_cache.as_ref().is_none_or(|cache| {
            !cache.exposed && cache.pages.as_vmo().reclaim_immutable_page(*idx, *paddr)
        })
    }

    fn remember_read_pages<'a>(
        &self,
        first: usize,
        pages: impl ExactSizeIterator<Item = &'a LockedCachePage>,
    ) -> Result<()> {
        let fs = self.fs_ref();
        let Some(vmo) = self.image_vmo.get() else {
            let entries = pages
                .enumerate()
                .map(|(offset, page)| (self.weak_self.clone(), first + offset, page.paddr()));
            return fs.clean.remember(entries, Self::reclaim_read_page);
        };
        let image = fs.image().ok_or(Errno::EIO)?;
        image.remember_pages(pages.enumerate().map(|(offset, page)| {
            (
                vmo.clone(),
                CachedImagePage {
                    index: first + offset,
                    paddr: page.paddr(),
                },
            )
        }))
    }

    fn remember_image_page_batch(pages: &[(Arc<Self>, LockedCachePage, usize)]) -> Result<()> {
        let Some((inode, _, _)) = pages.first() else {
            return Ok(());
        };
        let fs = inode.fs_ref();
        let image = fs.image().ok_or(Errno::EIO)?;
        let mut entries = SmallVec::<[_; MAX_IMAGE_BATCH_FILES]>::new();
        for (inode, page, _) in pages {
            let vmo = inode.image_vmo.get().ok_or(Errno::EIO)?;
            entries.push((
                vmo.clone(),
                CachedImagePage {
                    index: 0,
                    paddr: page.paddr(),
                },
            ));
        }
        image.remember_pages(entries.into_iter())
    }

    fn packed_image_file(&self) -> Result<Option<super::super::image_index::PackedFile>> {
        let Some(packed) = &self.packed else {
            return Ok(None);
        };
        self.fs_ref()
            .image()
            .ok_or(Errno::EIO)?
            .packed_file(packed, self.size())
            .map(Some)
    }

    pub(super) fn try_read_image_batch(&self) {
        let fs = self.fs_ref();
        let session = fs.session();
        if self.size() > PAGE_SIZE || !session.supports_image_batch_read() {
            return;
        }
        let thread = current_thread!();
        let Some(task) = thread.as_posix_thread() else {
            return;
        };
        let Some((parent, neighbours)) =
            fs.dir_index()
                .image_read_neighbours(self.nodeid(), self.generation(), task.tid())
        else {
            return;
        };
        let Some(demanded) = self.weak_self.upgrade().and_then(Self::prepare_image_page) else {
            return;
        };
        let mut pages = SmallVec::<[_; MAX_IMAGE_BATCH_FILES]>::new();
        pages.push(demanded);
        for file in neighbours {
            let Some(page) = fs
                .inode_cache()
                .try_get_image_inode(file.node, file.generation)
                .and_then(Self::prepare_image_page)
            else {
                continue;
            };
            pages.push(page);
        }
        if pages.len() < 2 {
            return;
        }

        let mut files = SmallVec::<[_; MAX_IMAGE_BATCH_FILES]>::new();
        let mut buffers = FuseReplyBufs::with_capacity(pages.len());
        for (inode, page, size) in &pages {
            let segment = Segment::from(page.deref().clone()).into();
            let Ok(buf) = FuseReplyBuf::map_prefix(segment, *size) else {
                return;
            };
            files.push(ImageRead::new(inode.nodeid(), *size as u32));
            buffers.push(buf);
        }
        if session.read_image_batch(parent, &files, buffers).is_err() {
            return;
        }
        if Self::remember_image_page_batch(&pages).is_err() {
            return;
        }
        for (_inode, page, size) in pages {
            page.writer().skip(size).fill_zeros(PAGE_SIZE - size);
            page.set_up_to_date();
        }
    }

    fn prepare_image_page(inode: Arc<Self>) -> Option<(Arc<Self>, LockedCachePage, usize)> {
        let mut inner = inode.inner.try_write()?;
        let size = inode.size();
        if !(1..=PAGE_SIZE).contains(&size) {
            return None;
        }
        // Never wait for a sibling's inode or page while holding a demanded page.
        let pages = &inode.ensure_page_cache(&mut inner).ok()?.pages;
        let page = pages.try_reserve_first_page().ok()??;
        drop(inner);
        Some((inode, page, size))
    }

    fn page_read_source(&self) -> Result<PageReadSource> {
        if self.fs_ref().image().is_some() {
            return Ok(PageReadSource::MappedImage);
        }
        if let Some(open_handle) = self.open_handles.find_readable_handle() {
            return Ok(PageReadSource::Open(open_handle));
        }
        if self.public_image_file {
            return Ok(PageReadSource::Image);
        }
        self.open_transient_handle(AccessMode::O_RDONLY)
            .map(PageReadSource::Open)
    }

    fn writable_page_handle(&self) -> Result<Arc<VirtioFsOpenHandle>> {
        if let Some(open_handle) = self.open_handles.find_writable_handle() {
            return Ok(open_handle);
        }

        self.open_transient_handle(AccessMode::O_RDWR)
    }

    pub(in crate::fs::fs_impls::virtiofs) fn invalidate_whole_page_cache(&self) -> Result<()> {
        self.inner.write().invalidate_page_cache()
    }
}

fn prepare_write_page(
    page_start: usize,
    locked_page: LockedCachePage,
    file_size: usize,
    session: &FuseSession,
) -> Result<PreparedWritePage> {
    let writeback_len = PAGE_SIZE.min(file_size - page_start);
    let data_buf = session.alloc_write_buf(writeback_len)?;
    let mut page_reader = locked_page.reader();
    page_reader.limit(writeback_len);
    data_buf
        .writer()
        .unwrap()
        .write_fallible(&mut page_reader.to_fallible())?;

    Ok(PreparedWritePage {
        writeback_len,
        locked_page,
        data_buf,
    })
}

fn submit_read_chunk(
    session: &FuseSession,
    nodeid: FuseNodeId,
    handle: PageReadSource,
    read_req: ReadReq,
    chunk: ReadChunk,
    io_batch: &mut IoBatch,
) -> Result<()> {
    let ReadChunk { pages, data_bufs } = chunk;
    let total_len = pages.len() * PAGE_SIZE;

    let complete_fn = move |status| {
        complete_read_pages(status, total_len, pages);
        // Keep the handle alive until the request completes or until the
        // completion closure is dropped on submission failure.
        drop(handle);
    };

    session
        .read_async(nodeid, read_req, data_bufs, Some(Box::new(complete_fn)))
        .map_err(Error::from)
        .map(|waiter| io_batch.push(waiter))
}

pub(in crate::fs::fs_impls::virtiofs) fn submit_lower_read(
    session: &FuseSession,
    handle: Arc<VirtioFsOpenHandle>,
    offset: usize,
    len: usize,
    pages: impl ExactSizeIterator<Item = LockedCachePage>,
    io_batch: &mut IoBatch,
) -> Result<()> {
    let mut chunk = ReadChunk::with_capacity(pages.len());
    for page in pages {
        chunk.push(page)?;
    }
    let ReadChunk { pages, data_bufs } = chunk;
    let req = ReadReq::new(handle.fh(), offset as u64, len as u32, handle.file_flags());
    let waiter = session.read_exact_async(
        handle.nodeid(),
        req,
        data_bufs,
        Box::new(move |status| {
            complete_read_pages(status, len, pages);
            drop(handle);
        }),
    )?;
    io_batch.push(waiter);
    Ok(())
}

fn submit_write_chunk(
    session: &FuseSession,
    nodeid: FuseNodeId,
    handle: Arc<VirtioFsOpenHandle>,
    write_offset: usize,
    chunk: WriteChunk,
    io_batch: &mut IoBatch,
) -> Result<()> {
    let (pages, data_bufs, total_len) = chunk.start_writeback();

    let pages = Arc::new(pages);
    let completion_pages = pages.clone();
    let write_req = WriteReq::new(
        handle.fh(),
        write_offset as u64,
        total_len as u32,
        handle.file_flags(),
        WriteFlags::WRITE_CACHE,
    );

    let complete_fn = move |status| {
        let success = matches!(status, FuseCompletion::Complete(_));
        for page in completion_pages.iter() {
            page.complete_writeback(success);
        }

        // Keep the handle alive until the request completes or until the
        // completion closure is dropped on submission failure.
        drop(handle);
    };

    match session.write_async(nodeid, write_req, data_bufs, Some(Box::new(complete_fn))) {
        Ok(waiter) => {
            io_batch.push(waiter);
            Ok(())
        }
        Err(err) => {
            for page in pages.iter() {
                page.complete_writeback(false);
            }
            Err(err.into())
        }
    }
}

fn complete_read_pages(
    status: FuseCompletion,
    read_size: usize,
    pages: impl IntoIterator<Item = LockedCachePage>,
) {
    let FuseCompletion::Complete(payload_len) = status else {
        return;
    };

    if payload_len > read_size {
        // The server returned more data than the request asked for; treat the
        // reply as malformed and leave the pages untouched.
        ostd::error!(
            "virtiofs read failed; payload length {} exceeds {}",
            payload_len,
            read_size
        );
        return;
    }

    for (page_idx, page) in pages.into_iter().enumerate() {
        let offset = page_idx * PAGE_SIZE;
        let received_len = payload_len.saturating_sub(offset).min(PAGE_SIZE);
        let padding_zero_len = PAGE_SIZE - received_len;
        if padding_zero_len != 0 {
            let mut writer = page.writer();
            writer.skip(received_len);
            writer.fill_zeros(padding_zero_len);
        }
        page.set_up_to_date();
    }
}

fn validate_page_range(start_idx: usize, page_count: usize, file_size: usize) -> Result<()> {
    if page_count == 0 {
        return Ok(());
    }

    let last_idx = start_idx
        .checked_add(page_count - 1)
        .ok_or_else(|| Error::with_message(Errno::EOVERFLOW, "virtiofs page index overflow"))?;
    let last_offset = last_idx
        .checked_mul(PAGE_SIZE)
        .ok_or_else(|| Error::with_message(Errno::EOVERFLOW, "virtiofs page offset overflow"))?;

    if last_offset >= file_size {
        return_errno_with_message!(Errno::EINVAL, "virtiofs page is beyond EOF");
    }

    Ok(())
}
