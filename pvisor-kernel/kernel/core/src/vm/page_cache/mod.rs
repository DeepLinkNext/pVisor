// SPDX-License-Identifier: MPL-2.0

//! Page-cache infrastructure shared by filesystems, memory mappings, and
//! writeback.
//!
//! This module is the filesystem-facing entry point to the page-cache
//! subsystem. A filesystem typically keeps one [`PageCache`] per file (or per
//! inode data stream) and uses it for buffered I/O, truncate/extend, and cache
//! invalidation.
//!
//! # Overview
//!
//! The subsystem is split into four layers with different responsibilities:
//!
//! - [`PageCache`] is the per-file façade used by filesystems. It exposes
//!   buffered I/O, resize, flush, and invalidation operations in filesystem
//!   terms.
//! - [`Vmo`] is the lower-level memory object underneath a page cache. It owns
//!   the page array, commits pages on demand, and is the abstraction shared
//!   with page-fault and mapping code.
//! - [`CachePage`] stores cached page contents, while
//!   [`cache_page::PageState`] records whether those contents are uninitialized,
//!   clean, or dirty.
//! - [`PageCacheBackend`] is the storage-facing contract used
//!   to make a page readable or durable.
//!
//! For a file with a backend, the steady-state flow is
//! `filesystem metadata -> PageCache -> Vmo -> PageCacheBackend`. Anonymous
//! page caches use the same `PageCache` / `Vmo` layers without a backend.
//!
//! # Responsibility Boundary
//!
//! `PageCache` manages page-aligned cache capacity and cached contents. The
//! filesystem still owns file size, extent or block mapping metadata, and the
//! higher-level locking that keeps those decisions stable while the page cache
//! is accessed.
//!
//! Stay at [`PageCache`] when the caller is operating in filesystem terms. Drop
//! to [`Vmo`] only when code needs the lower-level memory-object interface
//! directly, such as `mmap` setup or page-fault handling.
//!
//! # Synchronization Model
//!
//! The page-cache subsystem serializes per-page state transitions, including
//! the backend page states in [`cache_page::PageState`] and the auxiliary
//! writeback tracking bit in [`CachePageMeta`].
//!
//! [`PageCache`] is stored inside a filesystem-level lock or inode lock. It
//! prevents conflicting buffered I/O and resizing. However, it cannot prevent
//! concurrent page faults. They need to be synchronized with page table locks,
//! the reverse-mapping lock, and per-page locks. This module handles the
//! complexity in cooperation with [`super::vmar`].
//!
//! A complete overview of how cached file I/O ("read"/"write" below),
//! `O_DIRECT` file I/O ("read (direct)"/"write (direct)"), page cache
//! management operations ("resize"/"flush"/"evict"), and page faults
//! ("fault (load)"/"fault (store)") interact with each other when they are
//! invoked concurrently is shown below.
//!
//! |                | read            | write           | read (direct) | write (direct)  | resize      | flush       | evict       | fault (load) | fault (store) |
//! |----------------|-----------------|-----------------|---------------|-----------------|-------------|-------------|-------------|--------------|---------------|
//! | read           | N/A             |                 |               |                 |             |             |             |              |               |
//! | write          | inode*          | inode*          |               |                 |             |             |             |              |               |
//! | read (direct)  | N/A             | (flush)         | N/A           |                 |             |             |             |              |               |
//! | write (direct) | (flush + evict) | (flush + evict) | inode*        | inode*          |             |             |             |              |               |
//! | resize         | inode           | inode           | inode         | inode           | inode       |             |             |              |               |
//! | flush          | N/A             | page            | (flush)       | (flush + evict) | rmap + page | rmap + page |             |              |               |
//! | evict          | N/A             | page            | (flush)       | (flush + evict) | rmap + page | rmap + page | rmap + page |              |               |
//! | fault (load)   | N/A             | N/A             | N/A           | (flush + evict) | PT + xarray | N/A         | PT + page   | N/A          |               |
//! | fault (store)  | N/A             | N/A             | (flush)       | (flush + evict) | PT + xarray | PT + page   | PT + page   | N/A          | N/A           |
//!
//! The annotations in the table are explained below.
//!
//!  - If two operations have no semantic conflicts, even if they are called
//!    concurrently (e.g., if both operations try to read something), the
//!    corresponding entry is noted as `N/A`.
//!
//!  - Userspace programs should not mix cached and direct file I/O. Otherwise,
//!    data corruption caused by the program will be the user's fault. The
//!    corresponding entry is noted as `(OP)` where `OP` is the operation
//!    inserted by the filesystem before starting direct file I/O, which
//!    ensures the correctness when the two operations are called
//!    **sequentially**.
//!
//!  - For two operations protected by the inode lock, the entry is noted as
//!    `inode` or `inode*`. The latter, `inode*`, means that lock usage is not
//!    yet enforced at the page cache layer or the Rust type level (i.e.,
//!    [`PageCache`] operations do not yet take `&mut self`).
//!
//!  - In this table, `flush` and `evict` are assumed to be able to be called
//!    without holding the inode lock (e.g., under memory pressure). But as we
//!    have not implemented any related mechanisms, they can currently only be
//!    called from the filesystem while holding at least the inode read lock.
//!
//!  - For interactions between page faults and page cache management, the
//!    correct order of multiple locks is important to ensure that the cached
//!    page is always in a consistent state, even when operations are called
//!    concurrently. The corresponding entry is noted as `LockA + LockB`. We
//!    use `rmap` to denote the reverse-mapping lock, `PT` to denote the page
//!    table lock, `page` to denote the page lock, and `xarray` to denote the
//!    lock of VMO pages. For details, see the comments in the implementation.

use core::{ops::Range, sync::atomic::Ordering};

use align_ext::AlignExt;
use io_util::batch::IoBatch;
use ostd::mm::{VmIo, io::util::HasVmReaderWriter};
use smallvec::SmallVec;

use crate::prelude::*;

mod cache_page;
#[cfg(ktest)]
mod tests;
mod vmo;

pub(crate) use cache_page::{CachePage, CachePageExt, CachePageMeta, LockedCachePage};
pub use vmo::Vmo;
pub(crate) use vmo::{VmoCommitError, VmoFlags, VmoMapMode, VmoOptions};

/// The page cache for a file-like object.
///
/// This is the abstraction a filesystem usually stores in an inode: it handles
/// buffered reads and writes, writeback, invalidation, and page-cache resizing,
/// while delegating per-page population and writeback to the underlying [`Vmo`].
///
/// A `PageCache` owns cached page contents and a page-aligned capacity. It does
/// not own:
///
/// - the filesystem's file size (EOF);
/// - extent or block-mapping metadata; or
/// - the higher-level synchronization that keeps metadata, buffered I/O,
///   invalidation, and VM mappings coherent.
///
/// Filesystems backed by persistent or remote storage create it with
/// [`PageCache::new_with_backend`] and a [`PageCacheBackend`]. Use
/// [`PageCache::new_ram_file`] for sparse RAM files with space accounting,
/// and [`PageCache::new_anon`] for unaccounted anonymous buffers.
///
/// A `PageCache` is more than just an `Arc<Vmo>` wrapper. It acts as a unique
/// handle to the underlying [`Vmo`], enabling additional operations and
/// enforcing the correct concurrency contract (see the module-level
/// documentation of [`crate::vm::page_cache`]). Typically, a user (such as a
/// file system) should place a `PageCache` inside a [`Mutex`] or [`RwMutex`].
/// Operations requiring exclusive access to the page cache handle require
/// `&mut self`, so a proper inode or file system lock must be obtained in
/// advance.
///
/// Reach for [`PageCache::as_vmo`] only when a lower-level consumer such as
/// memory mapping or page-fault code must operate on the underlying [`Vmo`]
/// directly.
#[derive(Debug)]
pub(crate) struct PageCache(Arc<Vmo>);

impl PageCache {
    /// Creates a page cache with a backend and the specified initial capacity
    /// in bytes.
    pub(crate) fn new_with_backend(
        size: usize,
        backend: Weak<dyn PageCacheBackend>,
    ) -> Result<Self> {
        Ok(Self(VmoOptions::new_page_cache(size, backend).alloc()?))
    }

    /// Creates an anonymous page cache with the specified initial capacity in
    /// bytes.
    pub(crate) fn new_anon(size: usize) -> Result<Self> {
        Ok(Self(VmoOptions::new_anon(size).alloc()?))
    }

    /// Tracks allocated and reserved pages even on mounts without a quota.
    pub(crate) fn new_ram_file(free: Option<Arc<core::sync::atomic::AtomicUsize>>) -> Result<Self> {
        let mut cache = Self::new_anon(0)?;
        Arc::get_mut(&mut cache.0).unwrap().file_pages = Some(Box::new(vmo::FilePages::new(free)));
        Ok(cache)
    }

    /// Returns the wrapped [`Vmo`].
    pub(crate) fn as_vmo(&self) -> &Arc<Vmo> {
        &self.0
    }

    /// Returns the current page-cache capacity in bytes.
    ///
    /// This size is page-aligned and may exceed the file size. The filesystem
    /// remains responsible for tracking EOF separately.
    pub(crate) fn size(&self) -> usize {
        self.0.size()
    }

    /// Resizes the page-cache capacity to cover a new file size.
    ///
    /// `new_file_size` is the post-resize file size requested by the filesystem.
    /// The underlying cache capacity is rounded up to page boundaries. If the
    /// new size is smaller than the current size, pages that fall entirely
    /// within the truncated range will be decommitted (freed). For the page
    /// that is only partially truncated (i.e., the page containing the new
    /// boundary), the truncated portion will be filled with zeros instead.
    ///
    /// The `old_file_size` must be the file length before this resize. It is
    /// used to determine the boundary of previously valid data so that only the
    /// discarded range within a partially truncated tail page is zero-filled.
    ///
    /// Extending the page cache does not eagerly allocate pages and therefore
    /// cannot return an error. Shrinking may fail because it can zero-fill or
    /// decommit existing pages.
    ///
    /// # Size Synchronization
    ///
    /// `PageCache::resize` updates cache capacity, not the inode's EOF. The
    /// filesystem must keep that capacity synchronized with its own file size
    /// under the same inode- or file-level lock that excludes conflicting
    /// buffered I/O and resizing.
    ///
    /// For explicit truncation, release pages and reservations beyond the
    /// new EOF before publishing the smaller size. An equal-size truncate
    /// also cancels reservations beyond EOF. A RAM file write may grow the
    /// cache speculatively under the file write lock; publish only the EOF
    /// reached by the successful prefix before releasing that lock.
    ///
    /// Accordingly, `old_file_size` must be the pre-resize file size captured
    /// inside that resize critical section.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ostd::mm::PAGE_SIZE;
    ///
    /// use crate::vm::page_cache::PageCache;
    ///
    /// let mut page_cache = PageCache::new_anon(0).unwrap();
    ///
    /// page_cache.resize(PAGE_SIZE + 123, 0).unwrap();
    /// let mut file_size = PAGE_SIZE + 123;
    /// assert_eq!(page_cache.size(), 2 * PAGE_SIZE);
    ///
    /// // Truncate: shrink the page cache first, while passing the old file
    /// // size captured in the same critical section.
    /// let old_file_size = file_size;
    /// file_size = 512;
    /// page_cache.resize(file_size, old_file_size).unwrap();
    /// assert_eq!(page_cache.size(), PAGE_SIZE);
    /// ```
    pub(crate) fn resize(&mut self, new_file_size: usize, old_file_size: usize) -> Result<()> {
        if new_file_size <= old_file_size {
            self.0
                .discard_reservations(new_file_size.div_ceil(PAGE_SIZE)..usize::MAX);
        }
        self.resize_impl(new_file_size, old_file_size, true)
    }

    /// Reads at most to EOF, preserving a successful prefix on a user fault.
    pub(crate) fn read_ram_file(
        &self,
        offset: usize,
        eof: usize,
        writer: &mut VmWriter,
    ) -> Result<usize> {
        let len = writer.avail().min(eof.saturating_sub(offset));
        if len == 0 {
            return Ok(0);
        }
        let mut dst = writer.clone_exclusive();
        let result = self.0.read(offset, dst.limit(len));
        let copied = len - dst.avail();
        if copied == 0 {
            result?;
        }
        writer.skip(copied);
        Ok(copied)
    }

    /// Returns the committed byte count. Rollback is not a truncate: keep
    /// pre-existing KEEP_SIZE reservations outside the written range.
    pub(crate) fn write_ram_file(
        &mut self,
        offset: usize,
        eof: usize,
        reader: &mut VmReader,
    ) -> Result<usize> {
        let len = reader.remain();
        let end = offset.checked_add(len).ok_or(Errno::EFBIG)?;
        if end > eof {
            self.resize(end, eof)?;
        }
        let result = self.0.write(offset, reader);
        let written = len - reader.remain();
        let committed = if written == 0 {
            eof
        } else {
            eof.max(offset + written)
        };
        if committed < end {
            self.resize_impl(committed, end, false)?;
        }
        if written == 0 {
            result?;
        }
        Ok(written)
    }

    /// Reserves blocks and returns the logical EOF to publish under the file lock.
    pub(crate) fn reserve_ram_file(
        &mut self,
        range: Range<usize>,
        eof: usize,
        keep_size: bool,
    ) -> Result<usize> {
        let end = range.end;
        self.0.reserve_file_pages(range, keep_size)?;
        if !keep_size && end > eof {
            self.resize(end, eof)?;
            return Ok(end);
        }
        Ok(eof)
    }

    pub(crate) fn allocated_sectors(&self) -> usize {
        self.0.allocated_file_pages() * (PAGE_SIZE / 512)
    }

    pub(crate) fn seek_extent(&self, offset: usize, eof: usize, data: bool) -> Result<usize> {
        self.0.seek_anonymous_extent(offset, eof, data)
    }

    /// Reflects a size change already applied by the backing filesystem.
    /// The caller must invalidate cached pages affected by the change.
    pub(crate) fn resize_from_backing(&mut self, new_size: usize, old_size: usize) -> Result<()> {
        self.resize_impl(new_size, old_size, false)
    }

    fn resize_impl(
        &mut self,
        new_file_size: usize,
        old_file_size: usize,
        zero_tail: bool,
    ) -> Result<()> {
        let vmo = &self.0;
        assert!(vmo.flags.contains(VmoFlags::RESIZABLE));

        if zero_tail && new_file_size < old_file_size && !new_file_size.is_multiple_of(PAGE_SIZE) {
            let fill_zero_end = old_file_size.min(new_file_size.align_up(PAGE_SIZE));
            self.fill_zeros(new_file_size..fill_zero_end)?;
        } else if zero_tail
            && new_file_size > old_file_size
            && !old_file_size.is_multiple_of(PAGE_SIZE)
        {
            let fill_zero_end = new_file_size.min(old_file_size.align_up(PAGE_SIZE));
            self.fill_zeros(old_file_size..fill_zero_end)?;
        }

        let rmap = if new_file_size < old_file_size {
            Some(vmo.rmap.lock())
        } else {
            None
        };

        let new_cache_size = new_file_size.align_up(PAGE_SIZE);
        let locked_pages = vmo.pages.lock();
        let old_cache_size = vmo.size();
        if new_cache_size == old_cache_size {
            return Ok(());
        }

        vmo.size.store(new_cache_size, Ordering::Release);

        if let Some(locked_rmap) = rmap {
            let decommit_range = new_cache_size..old_cache_size;
            if let Some(backed_vmo) = vmo.as_backed_vmo() {
                backed_vmo.decommit_pages(locked_rmap, locked_pages, &decommit_range)?;
            } else {
                vmo.decommit_anon_pages(locked_rmap, locked_pages, decommit_range)?;
            }
        }

        Ok(())
    }

    /// Prepare a file write under the filesystem's write and resize lock.
    /// Dropping the reservation preserves file bytes and EOF.
    pub(crate) fn prepare_file_write(
        &mut self,
        range: Range<usize>,
        old_size: usize,
        journal_backed: bool,
    ) -> Result<impl FnOnce(&[u8]) + '_> {
        let first = range.start / PAGE_SIZE;
        let indices = first..range.end.div_ceil(PAGE_SIZE);
        // An unaligned 16 KiB WAL chunk touches at most five 4 KiB pages.
        let mut frames = SmallVec::<[CachePage; 5]>::new();
        frames
            .try_reserve_exact(indices.len())
            .map_err(|_| Error::new(Errno::ENOMEM))?;
        for idx in indices {
            let start = idx * PAGE_SIZE;
            let preserves_bytes =
                range.start > start || range.end < old_size.min(start + PAGE_SIZE);
            let page = if self.0.backend.is_some() && start < old_size && preserves_bytes {
                self.0.commit_on_internal(idx, vmo::CommitMode::Read)?
            } else {
                // Keep a new frame private until the journal accepts the write.
                let existing = self.0.pages.lock().load(idx as u64).map(|p| p.clone());
                match existing {
                    Some(page) => page,
                    None if self.0.backend.is_some() && range.start <= start => {
                        CachePage::alloc_uninit()?
                    }
                    None => CachePage::alloc_zero()?,
                }
            };
            frames.push(page);
        }
        Ok(move |data: &[u8]| {
            assert_eq!(data.len(), range.len());
            let mut reader = VmReader::from(data);
            for (idx, reserved) in (first..).zip(frames) {
                let start = idx * PAGE_SIZE;
                let page = {
                    let mut pages = self.0.pages.lock();
                    let mut slot = pages.cursor_mut(idx as u64);
                    // A private fault may have populated this slot during commit.
                    if let Some(page) = slot.load() {
                        page.clone()
                    } else {
                        slot.store(reserved.clone());
                        reserved
                    }
                };
                let page = page.lock();
                page.writer()
                    .skip(range.start.saturating_sub(start))
                    .write(&mut reader);
                // Fill and truncate already zero the EOF tail of initialized journal pages.
                if range.end < start + PAGE_SIZE
                    && range.end >= old_size
                    && (!journal_backed || page.state().is_uninit())
                {
                    let tail = range.end - start;
                    page.writer().skip(tail).fill_zeros(PAGE_SIZE - tail);
                }
                // The journal covers this write, not stores through a shared mapping.
                // Even a full overwrite can leave a writable PTE behind.
                if journal_backed && !page.state().is_dirty() {
                    page.set_up_to_date();
                } else {
                    page.set_dirty();
                }
            }
            if range.end > old_size {
                self.resize_from_backing(range.end, old_size).unwrap();
            }
        })
    }

    /// Reserves a missing first page without waiting for another initializer.
    pub(crate) fn try_reserve_first_page(&self) -> Result<Option<LockedCachePage>> {
        let page = self.0.commit_on_internal(0, vmo::CommitMode::Overwrite)?;
        Ok(page.try_lock().filter(|page| page.state().is_uninit()))
    }

    /// Clear a retained EOF page without reading or allocating a missing page.
    pub(crate) fn clear_resident_tail(&self, eof: usize) {
        let tail = eof % PAGE_SIZE;
        if tail == 0 {
            return;
        }
        let page = self
            .0
            .pages
            .lock()
            .load((eof / PAGE_SIZE) as u64)
            .map(|p| p.clone());
        if let Some(page) = page {
            let page = page.lock();
            page.writer().skip(tail).fill_zeros(PAGE_SIZE - tail);
        }
    }

    /// Flushes dirty pages in the specified range to the backend storage.
    ///
    /// This walks the current cache contents, submits writeback for pages that
    /// are dirty when this pass reaches them, and waits for the submitted I/O
    /// to complete.
    ///
    /// Filesystems that need `fsync`-like guarantees must still exclude
    /// concurrent writers or repeat the operation until their own ordering
    /// requirements are met.
    ///
    /// If the given range exceeds the current size of the page cache, only the pages within
    /// the valid range will be flushed.
    pub(crate) fn flush_range(&self, range: Range<usize>) -> Result<()> {
        let Some(vmo) = self.0.as_backed_vmo() else {
            return Ok(());
        };

        vmo.flush_dirty_pages(&range)
    }

    /// Freeze shared mappings for filesystem-managed synchronous writeback.
    /// A failed or skipped batch stays dirty for the next attempt.
    pub(crate) fn flush_mapped(
        &self,
        range: Range<usize>,
        flush: impl FnMut(&mut [(usize, LockedCachePage)]) -> Result<()>,
    ) -> Result<()> {
        let vmo = self.0.as_backed_vmo().ok_or(Errno::EIO)?;
        vmo.flush_dirty_pages_with(&range, flush)
    }

    /// Invalidate a private read-cache page without retiring its XArray slot.
    /// The caller excludes buffered readers and keeps the frame reclaimable.
    pub(crate) fn invalidate_private_page(&mut self, index: usize) -> bool {
        let Some(vmo) = Arc::get_mut(&mut self.0) else {
            return false;
        };
        if vmo.backend.is_none() {
            return false;
        }
        let pages = vmo.pages.lock();
        let Some(page) = pages.load(index as u64) else {
            return true;
        };
        let Some(locked) = page.try_lock_guard() else {
            return false;
        };
        locked.try_reset_clean()
    }

    /// Evicts clean pages within the specified range from the page cache.
    ///
    /// Only pages in the `UpToDate` state are removed. Dirty and uninitialized
    /// pages are left in place. This is useful for invalidating cached data that
    /// is no longer needed and can be re-read from the backend if necessary
    /// (e.g., before direct I/O operations).
    pub(crate) fn evict_range(&self, range: Range<usize>) -> Result<()> {
        let Some(vmo) = self.0.as_backed_vmo() else {
            return Ok(());
        };

        vmo.evict_up_to_date_pages(&range)
    }

    /// Flushes dirty pages and then evicts clean pages in the specified range.
    ///
    /// This is the standard preparation step before issuing direct I/O that must
    /// bypass the page cache. It uses the same locking requirements as
    /// [`PageCache::flush_range`] and [`PageCache::evict_range`].
    pub(crate) fn invalidate_range(&self, range: Range<usize>) -> Result<()> {
        let Some(vmo) = self.0.as_backed_vmo() else {
            return Ok(());
        };

        vmo.flush_dirty_pages(&range)?;
        vmo.evict_up_to_date_pages(&range)
    }

    /// Discard complete anonymous pages, preserving bytes around partial pages.
    /// The caller holds the same exclusive file lock as for resizing.
    pub(crate) fn punch_anonymous_hole(&self, range: Range<usize>) -> Result<()> {
        let start = range.start.align_up(PAGE_SIZE);
        let end = range.end.align_down(PAGE_SIZE);
        let vmo = &self.0;
        if start < end {
            vmo.discard_reservations(start / PAGE_SIZE..end / PAGE_SIZE);
        }
        let range = range.start..range.end.min(vmo.size());
        if range.is_empty() {
            return Ok(());
        }
        let end = end.min(vmo.size());
        if start >= end {
            return self.fill_zeros(range);
        }
        self.fill_zeros(range.start..start)?;
        self.fill_zeros(end..range.end)?;
        let mappings = vmo.rmap.lock();
        let pages = vmo.pages.lock();
        vmo.decommit_anon_pages(mappings, pages, start..end)
    }

    /// Fills the specified range of the page cache with zeros.
    ///
    /// Callers must hold the filesystem-level lock that serializes operations in
    /// the target range.
    pub(crate) fn fill_zeros(&self, range: Range<usize>) -> Result<()> {
        self.0.fill_zeros(range)
    }
}

impl VmIo for PageCache {
    fn read(&self, offset: usize, writer: &mut VmWriter) -> ostd::Result<()> {
        self.0.read(offset, writer)?;
        Ok(())
    }

    fn write(&self, offset: usize, reader: &mut VmReader) -> ostd::Result<()> {
        self.0.write(offset, reader)?;
        Ok(())
    }
}

/// A storage backend for a backed [`PageCache`].
///
/// This trait is the high-level contract used by the page-cache layer to load
/// page contents from storage and write dirty contents back. A successful read
/// makes the requested page usable by readers; a successful write makes the
/// page's current contents durable in the backend.
pub(crate) trait PageCacheBackend: Sync + Send {
    /// A file mapping was dropped, possibly during a split or merge. Other
    /// mappings and PTE references can still exist. Must not block or reclaim
    /// inline: the caller can hold VM and reverse mapping locks.
    fn mapping_dropped(&self) {}

    /// Preferred bounded window for buffered reads, in pages. Faults and writes
    /// use their own limits.
    fn read_batch_pages(&self) -> usize {
        Vmo::PAGE_BATCH_CAPACITY
    }

    /// Reads a page from the backend asynchronously.
    ///
    /// The caller may try to pass an index that exceeds the size of the
    /// underlying backend (e.g., the file size). This can occur if file
    /// truncation and a page fault occur at the same time. If this happens,
    /// this method should fail with `EINVAL`.
    fn read_page_async(
        &self,
        idx: usize,
        locked_page: LockedCachePage,
        io_batch: &mut IoBatch,
    ) -> Result<()>;

    /// Reads multiple pages from the backend asynchronously.
    ///
    /// Backends that can process several pages in one request should override
    /// this method. The default implementation submits each page separately.
    fn read_pages_async(&self, pages: PageRun<'_>, io_batch: &mut IoBatch) -> Result<()> {
        for (idx, locked_page) in pages.into_indexed() {
            self.read_page_async(idx, locked_page, io_batch)?;
        }
        Ok(())
    }

    /// Writes a page to the backend asynchronously.
    ///
    /// The locked page is prepared for writeback. If preparation fails,
    /// dropping the guard restores dirty state. After handing off writeback,
    /// the backend must complete it without taking the page or reverse-map lock.
    ///
    /// If the caller tries to pass an index that exceeds the size of the
    /// underlying backend (e.g., the file size), this method should fail with
    /// `EINVAL`. Note that this cannot happen until we support concurrent file
    /// truncation and page writeback.
    //
    // TODO: Revise this behavior once file truncation and page writeback can
    // happen concurrently.
    fn write_page_async(
        &self,
        idx: usize,
        locked_page: LockedCachePage,
        io_batch: &mut IoBatch,
    ) -> Result<()>;

    /// Writes multiple pages to the backend asynchronously.
    ///
    /// Backends that can process several pages in one request should override
    /// this method. The default implementation submits each page separately.
    fn write_pages_async(&self, pages: PageRun<'_>, io_batch: &mut IoBatch) -> Result<()> {
        for (idx, locked_page) in pages.into_indexed() {
            self.write_page_async(idx, locked_page, io_batch)?;
        }
        Ok(())
    }
}

impl dyn PageCacheBackend {
    /// Reads a page from the backend synchronously.
    pub(crate) fn read_page(&self, idx: usize, page: LockedCachePage) -> Result<()> {
        let mut io_batch = IoBatch::with_capacity(1);
        self.read_page_async(idx, page, &mut io_batch)?;
        io_batch.wait_all()?;
        Ok(())
    }
}

/// A non-empty run of consecutive logical page-cache indices.
///
/// The first item is at [`Self::start_idx`], and every following item is at the
/// next index.
pub(crate) struct PageRun<'a> {
    start_idx: usize,
    pages: &'a mut dyn ExactSizeIterator<Item = LockedCachePage>,
}

impl Iterator for PageRun<'_> {
    type Item = LockedCachePage;

    fn next(&mut self) -> Option<Self::Item> {
        let page = self.pages.next()?;
        self.start_idx += 1;
        Some(page)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.pages.size_hint()
    }
}

impl ExactSizeIterator for PageRun<'_> {}

impl<'a> PageRun<'a> {
    pub(super) fn new<I>(start_idx: usize, pages: &'a mut I) -> Self
    where
        I: ExactSizeIterator<Item = LockedCachePage>,
    {
        debug_assert!(pages.len() > 0);
        Self { start_idx, pages }
    }

    /// Returns the first logical page index in the run.
    pub(crate) fn start_idx(&self) -> usize {
        self.start_idx
    }

    /// Returns the ordered pages paired with their logical indices.
    fn into_indexed(self) -> impl ExactSizeIterator<Item = (usize, LockedCachePage)> {
        let start_idx = self.start_idx;
        self.pages
            .enumerate()
            .map(move |(offset, page)| (start_idx + offset, page))
    }
}
