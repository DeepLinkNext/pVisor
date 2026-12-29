// SPDX-License-Identifier: MPL-2.0

use aster_fuse::{
    EntryReply, FUSE_ROOT_ID, FuseInitFlags, FuseNodeId, ReadReq,
    ops::read_index::ReaddirplusOperation,
};
use aster_virtio::device::filesystem::device::AttrVersion;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use core::time::Duration;
use io_util::batch::IoBatch;
use ostd::mm::io::util::HasVmReaderWriter;

use super::{
    fs::VirtioFs,
    inode::{VirtioFsInode, metadata_from_attr},
    open_handle::OpenHandles,
    wal_file::{LOCAL_INO, WalInode, WalNode},
    wal_namespace::{
        CHUNK_BYTES, Error as NamespaceError, FILE_XATTR_MAX, FileXattrs, MAX_FILE_BYTES,
        Namespace, Operation, Outcome,
        wire::{PRIVATE_DATA_PAYLOAD_OFFSET, WRITE_PAYLOAD_OFFSET, WireError, Writer},
    },
    wal_stream::{Extents, Journal, Payload, TRANSFER, WriteReservation},
};
use crate::{
    fs::{
        file::{AccessMode, InodeMode, InodeType, StatusFlags},
        utils::DirentVisitor,
        vfs::{
            file_system::FileSystem,
            inode::{FileOps, Inode, Metadata, RenameMode},
            path::Dentry,
        },
    },
    prelude::*,
    process::{
        Gid, Uid, UserNamespace, credentials::capabilities::CapSet, posix_thread::AsPosixThread,
    },
    security::lsm::hooks as lsm_hooks,
    thread::work_queue::{self, WorkPriority},
    time::{
        Timer,
        clocks::{MonotonicClock, RealTimeCoarseClock},
        timer::Timeout,
    },
    vm::page_cache::{LockedCachePage, PageCache, PageCacheBackend, PageRun, Vmo},
};

const ROOT: u64 = 1;
const MAX_ENTRIES: usize = 4096;
const FRAME_BUFFER_BYTES: usize = 1024 * 1024;
const MAX_CLEAN_CACHE_BYTES: usize = 16 * 1024 * 1024;
const IMPORT_BYTES: u32 = 64 * 1024;
pub(super) const TAG: &str = "pvisor-wal-stage";

/// Only for an unpublished overlay workdir directory. Promotion preserves the
/// image identity; it is not a chown requested by the process creating a child.
pub(in crate::fs::fs_impls) fn copy_up_image_directory(
    source: &dyn Inode,
    temp: &dyn Inode,
) -> Result<bool> {
    if source.type_() != InodeType::Dir || !source.fs().has_stable_namespace() {
        return Ok(false);
    }
    let Some(target) = temp.downcast_ref::<WalInode>() else {
        return Ok(false);
    };
    if target.type_() != InodeType::Dir {
        return_errno!(Errno::ENOTDIR);
    }
    let attrs = source.metadata()?;
    target.fs_ref().wal_stage().unwrap().lock().set_attrs(
        target.ino(),
        attrs.uid,
        attrs.gid,
        attrs.mode,
    )?;
    Ok(true)
}

// Read the private window at promotion time. The parent and its children
// share the boot command line, but only a marked child gets this capability.
fn live_lower_enabled() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        use super::wal_namespace::{LIVE_LOWER_MAGIC, LIVE_LOWER_OFFSET};
        return crate::device::wal_header_bytes(LIVE_LOWER_OFFSET)
            .is_ok_and(|bytes| bytes.as_slice() == LIVE_LOWER_MAGIC);
    }
    #[cfg(not(target_arch = "x86_64"))]
    false
}

/// Bind an unpublished, resized workdir inode to the pinned WAL root lower.
pub(in crate::fs::fs_impls) fn bind_lower_file(
    source: &Arc<dyn Inode>,
    temp: &dyn Inode,
) -> Result<bool> {
    let Some(lower) = source.downcast_ref::<VirtioFsInode>() else {
        return Ok(false);
    };
    let Some(target) = temp.downcast_ref::<WalInode>() else {
        return Ok(false);
    };
    let size = lower.size();
    use super::wal_namespace::{LOWER_BIND_MAX, LOWER_BIND_MIN};
    if !(LOWER_BIND_MIN..=LOWER_BIND_MAX).contains(&(size as u64))
        || !lower.fs_ref().has_stable_namespace()
        || lower.ino() == 0
        || !live_lower_enabled()
    {
        return Ok(false);
    }
    let fs = target.fs_ref();
    let pages = target.pages()?.lock();
    let mut stage = fs.wal_stage().unwrap().lock();
    let reader = &pages.baseline;
    if stage.metadata(target.ino())?.size != size || reader.lower.get().is_some() {
        return_errno!(Errno::EIO);
    }
    stage.commit(Operation::BindLower {
        object: target.ino() & !LOCAL_INO,
        lower: lower.ino(),
        size: size as u64,
    })?;
    reader.lower.call_once(|| source.clone());
    reader.end.store(size, Ordering::Release);
    Ok(true)
}

pub(super) fn config() -> Option<(u64, u64)> {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    return crate::device::wal_stage_config();
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    None
}

pub(super) struct WalStage {
    writer: Writer,
    readdir_hint: Option<ReaddirHint>,
    objects: BTreeMap<u64, Arc<dyn Inode>>,
    mapped: BTreeSet<u64>,
    pub(super) idle_pages: IdlePages,
    baseline_objects: BTreeMap<u64, u64>,
    directories: BTreeMap<u64, Directory>,
    metadata: BTreeMap<u64, Metadata>,
    detached: Arc<DetachedInodes>,
}

struct ReaddirHint {
    directory: u64,
    revision: usize,
    offset: usize,
    name: Vec<u8>,
}

pub(super) type DetachedInodes = SpinLock<BTreeMap<u64, DetachedInode>>;

pub(super) struct DetachedInode {
    attrs: Metadata,
    directory: Option<Directory>,
    xattrs: Option<Arc<FileXattrs>>,
}

enum XattrTarget {
    Directory(u64),
    File(u64),
    Detached(Option<Arc<FileXattrs>>),
}

impl XattrTarget {
    fn entries<'a>(&'a self, view: &'a Namespace) -> &'a FileXattrs {
        static EMPTY: FileXattrs = FileXattrs::new();
        match self {
            Self::Directory(dir) => view.directory_attrs(*dir),
            Self::File(object) => view.file_xattrs(*object),
            Self::Detached(attrs) => attrs.as_deref(),
        }
        .unwrap_or(&EMPTY)
    }

    fn check_name(&self, name: &[u8]) -> Result<()> {
        let supported = match self {
            Self::Directory(_) => Namespace::supported_directory_xattr(name),
            Self::File(_) | Self::Detached(_) => Namespace::supported_file_xattr(name),
        };
        if !supported {
            return_errno!(Errno::EOPNOTSUPP);
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) struct Directory {
    id: u64,
    parent_ino: u64,
}

pub(super) type IdlePages = Arc<WalCache>;
pub(super) struct WalCache {
    queue: Mutex<CleanPages>,
    trim_timer: Arc<Timer>,
    trimming: AtomicBool,
    read_ahead: Mutex<ReadAhead>,
    scratch: Mutex<Vec<u8>>,
    base_pages: usize,
    max_pages: usize,
    active_pages: usize,
    reserve_pages: usize,
    pub(super) journal: Arc<Journal>,
}

// Busy pages must stay tracked even when they exceed the clean-page budget.
// Tree nodes avoid a contiguous hash-table allocation during a page fault.
#[derive(Default)]
struct CleanPages {
    sequence: u64,
    ages: BTreeMap<(usize, usize), u64>,
    pages: BTreeMap<u64, (usize, Weak<BaselineReader>)>,
}

impl CleanPages {
    fn remember(&mut self, idx: usize, owner: Weak<BaselineReader>) {
        let key = (owner.as_ptr() as usize, idx);
        let age = self.sequence;
        self.sequence = age.wrapping_add(1);
        if let Some(old) = self.ages.insert(key, age) {
            self.pages.remove(&old);
        }
        self.pages.insert(age, (idx, owner));
    }

    fn pop_oldest(&mut self) -> Option<(usize, Weak<BaselineReader>)> {
        let (_, (idx, owner)) = self.pages.pop_first()?;
        self.ages.remove(&(owner.as_ptr() as usize, idx));
        Some((idx, owner))
    }
}

// One window per mount, not per open file. Only immutable journal offsets
// identify cached bytes; the file cursor is a prediction, never a cache key.
#[derive(Default)]
struct ReadAhead {
    owner: Weak<BaselineReader>,
    next: usize,
    streak: usize,
    source: usize,
    bytes: Vec<u8>,
}

impl ReadAhead {
    fn page(
        &mut self,
        reader: &BaselineReader,
        edits: &Extents,
        start: usize,
        source: usize,
    ) -> Option<&[u8]> {
        let end = start + PAGE_SIZE;
        if self.next != start || !self.owner.ptr_eq(&reader.weak_self) {
            self.owner = reader.weak_self.clone();
            self.streak = 0;
        }
        self.next = end;
        self.streak += 1;
        if let Some(at) = source.checked_sub(self.source)
            && at + PAGE_SIZE <= self.bytes.len()
        {
            return Some(&self.bytes[at..at + PAGE_SIZE]);
        }

        let count = match self.streak {
            1 | 2 => return None,
            3 | 4 => 2,
            5..=8 => 4,
            _ => 8,
        };
        let cache = &reader.idle;
        if osdk_frame_allocator::load_total_free_size() / PAGE_SIZE <= cache.reserve_pages + count {
            return None;
        }
        let rest = edits
            .parts(end..start + count * PAGE_SIZE)
            .take_while(|(next, _)| next.end.is_multiple_of(PAGE_SIZE));
        let (_, span) = Extents::read_span(start..end, source, rest);
        if span == PAGE_SIZE || !cache.journal.in_spool(source, span) {
            return None;
        }
        self.bytes
            .try_reserve_exact(span.saturating_sub(self.bytes.len()))
            .ok()?;
        self.bytes.resize(span, 0);
        if cache.journal.read(source, &mut self.bytes).is_err() {
            // A partial reply must not be reused under the previous log offset.
            self.bytes.clear();
            self.streak = 0;
            return None;
        }
        self.source = source;
        Some(&self.bytes[..PAGE_SIZE])
    }
}

impl WalCache {
    // Many VMAs can disappear together on process exit. Delay a single pass
    // so page-table teardown can finish before we test frame references.
    fn schedule_trim(&self) {
        let mut timer = self.trim_timer.lock();
        if timer.expired_time().is_zero() {
            timer.set_timeout(Timeout::After(Duration::from_millis(250)));
        }
    }

    fn trim_unmapped(&self) {
        if self.trimming.swap(true, Ordering::Acquire) {
            self.schedule_trim();
            return;
        }
        // Visit at most one queue length. Release the queue between batches
        // so a fault never has to wait for a whole working set to drain.
        let mut remaining = self.queue.lock().pages.len();
        while remaining != 0 {
            let mut idle = self.queue.lock();
            if idle.pages.len() <= self.max_pages {
                break;
            }
            let batch = remaining.min(128);
            BaselineReader::trim_to(&mut idle, self.max_pages, batch, true);
            remaining -= batch;
        }
        self.trimming.store(false, Ordering::Release);
    }

    pub(super) fn reclaim_for_fault(&self) {
        if let Some(mut idle) = self.queue.try_lock() {
            BaselineReader::trim_to(&mut idle, 0, 32, false);
        }
    }

    fn page_target(&self, tracked: usize, free: usize) -> usize {
        if tracked <= self.base_pages {
            return self.base_pages;
        }
        // Return only the deficit below the reserve, not the entire working set.
        tracked
            .saturating_sub(self.reserve_pages.saturating_sub(free))
            .clamp(self.base_pages, self.max_pages)
    }
}

struct PageWriteGuard<'a>(&'a BaselineReader);

impl Drop for PageWriteGuard<'_> {
    fn drop(&mut self) {
        self.0.writing.store(false, Ordering::Release);
    }
}

pub(super) struct BaselineReader {
    edits: Mutex<Extents>,
    weak_self: Weak<Self>,
    writing: AtomicBool,
    inode: Weak<VirtioFsInode>,
    lower: spin::Once<Arc<dyn Inode>>,
    end: AtomicUsize,
    handles: OpenHandles,
    cache: spin::Once<Weak<Vmo>>,
    idle: IdlePages,
}

fn read_batch(mut pages: usize, mut reserve: impl FnMut(usize) -> bool) -> Result<usize> {
    while !reserve(pages * PAGE_SIZE) {
        if pages <= 1 {
            return_errno!(Errno::ENOMEM);
        }
        pages = pages.div_ceil(2);
    }
    Ok(pages)
}

#[cfg(ktest)]
mod tests {
    use super::*;
    use ostd::prelude::ktest;

    #[ktest]
    fn read_batch_falls_back_to_whole_pages() {
        assert_eq!(read_batch(15, |_| true).unwrap(), 15);
        assert_eq!(read_batch(15, |n| n <= 4 * PAGE_SIZE).unwrap(), 4);
        assert_eq!(read_batch(3, |n| n <= PAGE_SIZE).unwrap(), 1);
        assert!(read_batch(16, |_| false).is_err());
    }
}

impl BaselineReader {
    fn write_guard(&self) -> PageWriteGuard<'_> {
        let _guard = self.idle.queue.lock();
        self.writing.store(true, Ordering::Relaxed);
        PageWriteGuard(self)
    }

    fn fill(&self, first: usize, pages: &[LockedCachePage]) -> Result<()> {
        let start = first * PAGE_SIZE;
        let end = start + pages.len() * PAGE_SIZE;
        let edits = self.edits.lock();
        let overlap = edits.last_overlap(start..end);
        if overlap.is_some() || self.lower.get().is_some() {
            // Clean lower ranges take the same merge path as gaps between edits.
            let full_page = overlap.and_then(|(range, source)| {
                (pages.len() == 1 && range == (start..end)).then_some(source)
            });
            if let Some(source) = full_page
                && let Some(mut window) = self.idle.read_ahead.try_lock()
                && let Some(bytes) = window.page(self, &edits, start, source)
            {
                pages[0].writer().write(&mut VmReader::from(bytes));
                pages[0].set_up_to_date();
                drop(window);
                drop(edits);
                self.remember_clean(first, 1);
                return Ok(());
            }
            if let Some(source) = full_page {
                self.idle.journal.read_into(source, pages[0].writer())?;
            } else {
                // Never wait for another file's I/O to reuse the mount scratch space.
                let mut shared = self.idle.scratch.try_lock();
                let mut local = Vec::new();
                let buf = shared.as_deref_mut().unwrap_or(&mut local);
                buf.clear();
                let batch = read_batch(pages.len(), |bytes| buf.try_reserve_exact(bytes).is_ok())?;
                for (i, chunk) in pages.chunks(batch).enumerate() {
                    buf.clear();
                    buf.resize(chunk.len() * PAGE_SIZE, 0);
                    self.fill_edits(&edits, start + i * batch * PAGE_SIZE, buf)?;
                    let mut src = VmReader::from(buf.as_slice());
                    for page in chunk {
                        page.writer().write(&mut src);
                    }
                }
            }
            // Publish only after all reads succeed.
            for page in pages {
                page.set_up_to_date();
            }
            drop(edits);
            self.remember_clean(first, pages.len());
            return Ok(());
        }
        drop(edits);
        self.fill_original(first, pages)
    }

    fn fill_edits(&self, edits: &Extents, start: usize, buf: &mut Vec<u8>) -> Result<()> {
        let journal = &self.idle.journal;
        let end = start + buf.len();
        let mut pos = start;
        let mut parts = edits.parts(start..end);
        while let Some((range, source)) = parts.next() {
            self.read_original(pos, &mut buf[pos - start..range.start - start])?;
            pos = range.end;
            let (mut file_end, mut span) = Extents::read_span(range.clone(), source, parts.clone());
            let base = range.start - start;
            let extra = (base + span).saturating_sub(buf.len());
            if extra != 0 && buf.try_reserve_exact(extra).is_err() {
                span = range.len();
                file_end = pos;
            }
            buf.resize(buf.len().max(base + span), 0);
            journal.read(source, &mut buf[base..base + span])?;
            while pos < file_end {
                let (next, offset) = parts.next().unwrap();
                let at = base + (offset - source);
                buf.copy_within(at..at + next.len(), pos - start);
                pos = next.end;
            }
            // A sparse suffix must not expose any framing bytes.
            buf[pos - start..base + span].fill(0);
        }
        buf.truncate(end - start);
        self.read_original(pos, &mut buf[pos - start..])
    }

    fn read_original(&self, offset: usize, dst: &mut [u8]) -> Result<()> {
        let len = self
            .end
            .load(Ordering::Acquire)
            .saturating_sub(offset)
            .min(dst.len());
        if len == 0 {
            return Ok(());
        }
        if let Some(lower) = self.lower.get() {
            let mut done = 0;
            while done < len {
                let mut writer = VmWriter::from(&mut dst[done..len]).to_fallible();
                let n = lower.read_at(offset + done, &mut writer, StatusFlags::O_NOATIME)?;
                if n == 0 || n > len - done {
                    return_errno!(Errno::EIO);
                }
                done += n;
            }
            return Ok(());
        }
        let inode = self.inode.upgrade().ok_or(Errno::EIO)?;
        let handle = self.handles.find_readable_handle().ok_or(Errno::EBADF)?;
        let fs = inode.fs_ref();
        let session = fs.session();
        let buf = session.alloc_read_buf(len)?;
        let mut done = 0;
        while done < len {
            let n = session.read(
                inode.nodeid(),
                ReadReq::new(handle.fh(), (offset + done) as u64, (len - done) as u32, 0),
                buf.clone(),
            )?;
            if n == 0 || n > len - done {
                return_errno!(Errno::EIO);
            }
            buf.reader()?
                .limit(n)
                .read(&mut VmWriter::from(&mut dst[done..done + n]));
            done += n;
        }
        Ok(())
    }

    fn fill_original(&self, first: usize, pages: &[LockedCachePage]) -> Result<()> {
        let offset = first * PAGE_SIZE;
        let len = self
            .end
            .load(Ordering::Acquire)
            .saturating_sub(offset)
            .min(pages.len() * PAGE_SIZE);
        if len != 0 {
            let inode = self.inode.upgrade().ok_or(Errno::EIO)?;
            let handle = self.handles.find_readable_handle().ok_or(Errno::EBADF)?;
            let fs = inode.fs_ref();
            let session = fs.session();
            let buf = session.alloc_read_buf(len)?;
            let mut done = 0;
            while done < len {
                let count = session.read(
                    inode.nodeid(),
                    ReadReq::new(handle.fh(), (offset + done) as u64, (len - done) as u32, 0),
                    buf.clone(),
                )?;
                if count == 0 || count > len - done {
                    return_errno!(Errno::EIO);
                }
                let mut copied = 0;
                while copied < count {
                    let pos = done + copied;
                    let len = (PAGE_SIZE - pos % PAGE_SIZE).min(count - copied);
                    pages[pos / PAGE_SIZE]
                        .writer()
                        .skip(pos % PAGE_SIZE)
                        .write(buf.reader()?.skip(copied).limit(len));
                    copied += len;
                }
                done += count;
            }
        }
        for (i, page) in pages.iter().enumerate() {
            let used = len.saturating_sub(i * PAGE_SIZE).min(PAGE_SIZE);
            page.writer().skip(used).fill_zeros(PAGE_SIZE - used);
            page.set_up_to_date();
        }
        self.remember_clean(first, pages.len());
        Ok(())
    }

    fn remember_clean(&self, first: usize, count: usize) {
        let mut idle = self.idle.queue.lock();
        for idx in first..first + count {
            idle.remember(idx, self.weak_self.clone());
        }
        Self::trim(&self.idle, &mut idle, count);
    }

    fn trim(cache: &WalCache, idle: &mut CleanPages, count: usize) {
        if idle.pages.len() <= cache.base_pages {
            return;
        }
        let free = osdk_frame_allocator::load_total_free_size() / PAGE_SIZE;
        let target = cache.page_target(idle.pages.len(), free);
        // Avoid repeatedly scanning a hot set of mapped pages on every fault.
        // Below the reserve, reclaim mapped pages with the normal scan budget.
        let protect = free > cache.reserve_pages && idle.pages.len() <= cache.active_pages;
        let limit = count + if protect { 1 } else { 16 };
        Self::trim_to(idle, target, limit, protect);
    }

    fn trim_to(idle: &mut CleanPages, target: usize, limit: usize, protect: bool) {
        let attempts = idle.pages.len().min(limit);
        for _ in 0..attempts {
            if idle.pages.len() <= target {
                break;
            }
            let (idx, owner) = idle.pop_oldest().unwrap();
            if let Some(owner) = owner.upgrade()
                && (owner.writing.load(Ordering::Acquire)
                    || owner
                        .cache
                        .get()
                        .and_then(Weak::upgrade)
                        .is_some_and(|v| !v.try_reclaim_clean_page(idx, protect)))
            {
                idle.remember(idx, Arc::downgrade(&owner));
            }
        }
    }
}

impl PageCacheBackend for BaselineReader {
    fn mapping_dropped(&self) {
        self.idle.schedule_trim();
    }

    fn read_page_async(&self, idx: usize, page: LockedCachePage, _: &mut IoBatch) -> Result<()> {
        self.fill(idx, core::slice::from_ref(&page))
    }

    fn read_pages_async(&self, mut pages: PageRun<'_>, _: &mut IoBatch) -> Result<()> {
        while pages.len() != 0 {
            let first = pages.start_idx();
            let batch: smallvec::SmallVec<[_; TRANSFER / PAGE_SIZE]> =
                (&mut pages).take(TRANSFER / PAGE_SIZE).collect();
            self.fill(first, &batch)?;
        }
        Ok(())
    }

    fn write_page_async(&self, _: usize, _: LockedCachePage, _: &mut IoBatch) -> Result<()> {
        return_errno!(Errno::EROFS)
    }
}

pub(super) struct WalPages {
    cache: PageCache,
    baseline: Arc<BaselineReader>,
}

impl WalPages {
    pub(super) fn from_baseline(
        inode: Weak<VirtioFsInode>,
        size: usize,
        idle: IdlePages,
    ) -> Result<Self> {
        let reader = Arc::new_cyclic(|weak| BaselineReader {
            edits: Mutex::new(Extents::default()),
            weak_self: weak.clone(),
            writing: AtomicBool::new(false),
            inode,
            lower: spin::Once::new(),
            end: AtomicUsize::new(size),
            handles: OpenHandles::new(),
            cache: spin::Once::new(),
            idle,
        });
        let cache = PageCache::new_with_backend(
            size,
            Arc::downgrade(&reader) as Weak<dyn PageCacheBackend>,
        )?;
        reader.cache.call_once(|| Arc::downgrade(cache.as_vmo()));
        Ok(Self {
            cache,
            baseline: reader,
        })
    }

    pub(super) fn bind(&self, handle: &Arc<super::open_handle::VirtioFsOpenHandle>) {
        self.baseline.handles.insert(handle);
    }

    pub(super) fn vmo(&self) -> Arc<Vmo> {
        self.cache.as_vmo().clone()
    }

    // Caller holds the same per-file mutex as write and truncate. Append
    // frozen bytes directly: writing back through write_chunk would relock them.
    pub(super) fn flush_mapped(
        &self,
        stage: &Mutex<WalStage>,
        ino: u64,
        object: u64,
    ) -> Result<()> {
        let size = stage.lock().metadata(ino)?.size;
        self.cache.flush_mapped(0..size, |batch| {
            for run in batch.chunk_by_mut(|a, b| a.0 + 1 == b.0) {
                for pages in run.chunks_mut(CHUNK_BYTES / PAGE_SIZE) {
                    let offset = pages[0].0 * PAGE_SIZE;
                    let len = (size - offset).min(pages.len() * PAGE_SIZE);
                    let mut reservation = self.baseline.idle.journal.reserve_write(len)?;
                    let data = &mut reservation.payload;
                    data.try_reserve_exact(len.saturating_sub(data.len()))
                        .map_err(|_| Error::new(Errno::ENOMEM))?;
                    data.resize(len, 0);
                    for ((_, page), dst) in pages.iter().zip(data.chunks_mut(PAGE_SIZE)) {
                        page.reader().read(&mut VmWriter::from(dst));
                    }
                    WalStage::publish_write(
                        stage,
                        (ino, object),
                        &self.baseline,
                        offset..offset + len,
                        size,
                        &mut reservation,
                        |_| {
                            for (_, page) in pages.iter_mut() {
                                page.finish_writeback();
                            }
                        },
                    )?;
                    self.baseline
                        .remember_clean(offset / PAGE_SIZE, pages.len());
                }
            }
            Ok(())
        })
    }

    /// A page is data if covered by the retained baseline or any live write.
    /// Cache residency is unrelated: WAL pages can be reclaimed and refaulted.
    pub(super) fn seek_extent(&self, offset: usize, eof: usize, data: bool) -> Result<usize> {
        let first = offset / PAGE_SIZE * PAGE_SIZE;
        let baseline = self.baseline.end.load(Ordering::Acquire);
        let edits = self.baseline.edits.lock();
        let mut ranges = edits.parts(first..eof).map(|(range, _)| range);
        if data {
            if first < baseline {
                return Ok(offset);
            }
            let next = ranges.next().ok_or(Errno::ENXIO)?;
            return Ok(offset.max(next.start / PAGE_SIZE * PAGE_SIZE));
        }

        let mut end = first.max(baseline.div_ceil(PAGE_SIZE) * PAGE_SIZE);
        for range in ranges {
            if range.start / PAGE_SIZE * PAGE_SIZE > end {
                break;
            }
            end = end.max(range.end.div_ceil(PAGE_SIZE) * PAGE_SIZE);
        }
        Ok(end.clamp(offset, eof))
    }

    pub(super) fn read(&self, size: usize, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        let length = size.saturating_sub(offset).min(writer.avail());
        let mut limited = writer.clone_exclusive();
        let result = self.cache.as_vmo().read(offset, limited.limit(length));
        let copied = length - limited.avail();
        writer.skip(copied);
        if copied == 0 {
            result?;
        }
        // A hit can follow a burst of anonymous allocations without any new admission.
        if copied != 0
            && osdk_frame_allocator::load_total_free_size() / PAGE_SIZE
                < self.baseline.idle.reserve_pages
        {
            let cache = &self.baseline.idle;
            BaselineReader::trim(cache, &mut cache.queue.lock(), 0);
        }
        Ok(copied)
    }
}

impl WalStage {
    pub(super) fn load(
        fs: &Arc<VirtioFs>,
        root: &Arc<VirtioFsInode>,
        (baseline, generation): (u64, u64),
    ) -> Result<Self> {
        let mut entries = Vec::new();
        let mut objects: BTreeMap<u64, Arc<dyn Inode>> = BTreeMap::new();
        let mut baseline_objects = BTreeMap::new();
        let mut root_attrs = root.cached_metadata();
        root_attrs.nr_hard_links = 2;
        let mut metadata = BTreeMap::from([(root.ino(), root_attrs)]);
        let mut directories = BTreeMap::from([(
            root.ino(),
            Directory {
                id: ROOT,
                parent_ino: root.ino(),
            },
        )]);
        let mut pending = VecDeque::from([root.clone()]);
        while let Some(directory) = pending.pop_front() {
            let parent = directories[&directory.ino()].id;
            let children = Self::load_children(fs, &directory, MAX_ENTRIES - entries.len())?;
            for (name, inode, mut attrs) in children {
                if !matches!(attrs.type_, InodeType::Dir | InodeType::File)
                    || (attrs.type_ == InodeType::File && attrs.nr_hard_links != 1)
                    || inode.ino() & LOCAL_INO != 0
                    || metadata.contains_key(&inode.ino())
                {
                    return_errno_with_message!(
                        Errno::EOPNOTSUPP,
                        "WAL stage requires directories and regular files without aliases"
                    );
                }
                let object = entries.len() as u64 + 1;
                if attrs.type_ == InodeType::Dir {
                    attrs.nr_hard_links = 2;
                    metadata.get_mut(&directory.ino()).unwrap().nr_hard_links += 1;
                    directories.insert(
                        inode.ino(),
                        Directory {
                            id: object + 1,
                            parent_ino: directory.ino(),
                        },
                    );
                    pending.push_back(inode.clone());
                } else if attrs.size as u64 <= MAX_FILE_BYTES
                    && attrs.mode.bits() & 0o200 != 0
                    && !attrs
                        .mode
                        .intersects(InodeMode::S_ISUID | InodeMode::S_ISGID)
                {
                    baseline_objects.insert(inode.ino(), object);
                }
                metadata.insert(inode.ino(), attrs);
                entries.push((parent, name.into_bytes(), object));
                objects.insert(object, inode);
            }
        }
        let mut namespace = Namespace::new(
            baseline,
            generation,
            directories.values().map(|dir| dir.id).collect(),
            entries,
            usize::MAX,
        )
        .map_err(|_| Error::new(Errno::EINVAL))?;
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        {
            let bytes = crate::device::wal_header_bytes(super::wal_namespace::ROOT_MASK_OFFSET)?;
            if !bytes.is_empty() {
                let masks = core::str::from_utf8(&bytes).map_err(|_| Error::new(Errno::EINVAL))?;
                namespace
                    .set_root_masks(masks)
                    .map_err(|_| Error::new(Errno::EINVAL))?;
            }
        }
        namespace.admit_baseline_writes(baseline_objects.values().copied());
        let ram = crate::vm::mem_total();
        Ok(Self {
            writer: Writer::new(namespace, FRAME_BUFFER_BYTES),
            readdir_hint: None,
            objects,
            mapped: BTreeSet::new(),
            idle_pages: Arc::new_cyclic(|weak: &Weak<WalCache>| WalCache {
                trimming: AtomicBool::new(false),
                trim_timer: {
                    let weak = weak.clone();
                    MonotonicClock::timer_manager().create_timer(move |guard| {
                        drop(guard);
                        let weak = weak.clone();
                        work_queue::submit_work_func(
                            move || {
                                if let Some(cache) = weak.upgrade() {
                                    cache.trim_unmapped();
                                }
                            },
                            WorkPriority::Normal,
                        );
                    })
                },
                queue: Mutex::new(CleanPages::default()),
                read_ahead: Mutex::new(ReadAhead::default()),
                scratch: Mutex::new(Vec::new()),
                base_pages: (ram / 32).min(MAX_CLEAN_CACHE_BYTES) / PAGE_SIZE,
                max_pages: (ram / 8).min(MAX_CLEAN_CACHE_BYTES) / PAGE_SIZE,
                active_pages: ram / 4 / PAGE_SIZE,
                reserve_pages: (ram / 8).max(16 << 20) / PAGE_SIZE,
                journal: Arc::new(Journal::new(fs.session().clone())),
            }),
            baseline_objects,
            directories,
            metadata,
            detached: Arc::new(SpinLock::new(BTreeMap::new())),
        })
    }

    fn load_children(
        fs: &Arc<VirtioFs>,
        directory: &VirtioFsInode,
        budget: usize,
    ) -> Result<Vec<(String, Arc<VirtioFsInode>, Metadata)>> {
        if !fs
            .session()
            .negotiated_flags()
            .contains(FuseInitFlags::DO_READDIRPLUS)
        {
            return Self::load_names(directory, budget)?
                .into_iter()
                .map(|name| {
                    let (reply, version) = fs.dir_index().lookup(directory.nodeid(), &name)?;
                    Self::import_entry(fs, name, reply, version)
                })
                .collect();
        }

        let session = fs.session();
        let node = directory.nodeid();
        let handle = directory.open_directory_handle(AccessMode::O_RDONLY, StatusFlags::empty())?;
        let mut children = Vec::new();
        let mut seen = BTreeSet::from([0]);
        let mut offset = 0;
        loop {
            let version = session.snapshot_attr_version();
            let page = session.do_fuse_op(
                node,
                ReaddirplusOperation::new(ReadReq::new(handle.fh(), offset, IMPORT_BYTES, 0)),
            )?;
            if page.valid && page.next_offset.is_none() && page.records.is_empty() {
                break;
            }
            let mut records = page.records.into_iter();
            let result = (|| -> Result<u64> {
                let next = page
                    .next_offset
                    .filter(|_| page.valid)
                    .ok_or_else(|| Error::new(Errno::EIO))?;
                if seen.len() > budget + 2 || !seen.insert(next) {
                    return_errno!(Errno::EIO);
                }
                for record in records.by_ref() {
                    let node = record.entry.nodeid();
                    let Some(name) = record.name else {
                        Self::forget_plus_entry(fs, node);
                        continue;
                    };
                    if children.len() >= budget {
                        Self::forget_plus_entry(fs, node);
                        return_errno!(Errno::E2BIG);
                    }
                    if node.as_u64() == 0 || node == FUSE_ROOT_ID {
                        return_errno!(Errno::EIO);
                    }
                    children.push(Self::import_entry(fs, name, record.entry, version)?);
                }
                Ok(next)
            })();
            for record in records {
                Self::forget_plus_entry(fs, record.entry.nodeid());
            }
            offset = result?;
        }
        children.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        Ok(children)
    }

    fn import_entry(
        fs: &Arc<VirtioFs>,
        name: String,
        reply: EntryReply,
        version: AttrVersion,
    ) -> Result<(String, Arc<VirtioFsInode>, Metadata)> {
        let attrs = metadata_from_attr(reply.attr(), fs.container_device_id());
        let (inode, _) = fs.lookup_inode_observed(reply, version)?;
        Ok((name, inode, attrs))
    }

    fn forget_plus_entry(fs: &Arc<VirtioFs>, node: FuseNodeId) {
        if node.as_u64() != 0 && node != FUSE_ROOT_ID {
            fs.defer_forget(node, 1);
        }
    }

    fn load_names(directory: &VirtioFsInode, budget: usize) -> Result<Vec<String>> {
        let mut names = Vec::new();
        let mut cookie = 0;
        loop {
            let read = directory.readdir_at(cookie, &mut names)?;
            if read == 0 {
                break;
            }
            if names.len() > budget + 2 {
                return_errno!(Errno::E2BIG);
            }
            cookie = cookie
                .checked_add(read)
                .ok_or_else(|| Error::new(Errno::EIO))?;
        }
        names.retain(|name| name != "." && name != "..");
        if names.len() > budget {
            return_errno!(Errno::E2BIG);
        }
        names.sort_unstable();
        Ok(names)
    }

    fn directory(&self, ino: u64) -> Result<Directory> {
        self.directories
            .get(&ino)
            .copied()
            .or_else(|| {
                self.detached
                    .lock()
                    .get(&ino)
                    .and_then(|entry| entry.directory)
            })
            .ok_or_else(|| Error::new(Errno::ENOTDIR))
    }

    pub(super) fn lookup(&self, parent: u64, name: &str) -> Result<Arc<dyn Inode>> {
        let directory = self.directory(parent)?.id;
        let object = self
            .writer
            .view()
            .lookup(directory, name.as_bytes())
            .map_err(|_| Error::new(Errno::EINVAL))?
            .ok_or_else(|| Error::new(Errno::ENOENT))?;
        Ok(self.objects[&object].clone())
    }

    pub(super) fn metadata(&self, ino: u64) -> Result<Metadata> {
        self.metadata
            .get(&ino)
            .copied()
            .or_else(|| self.detached.lock().get(&ino).map(|entry| entry.attrs))
            .ok_or_else(|| Error::new(Errno::EIO))
    }

    fn edit_metadata(&mut self, ino: u64, edit: impl FnOnce(&mut Metadata)) {
        if let Some(attrs) = self.metadata.get_mut(&ino) {
            edit(attrs);
        } else {
            edit(&mut self.detached.lock().get_mut(&ino).unwrap().attrs);
        }
    }

    pub(super) fn can_write_baseline(&self, ino: u64) -> bool {
        self.baseline_objects.contains_key(&ino)
    }

    pub(super) fn track_mapping(&mut self, object: u64) {
        if self.objects.contains_key(&object) {
            self.mapped.insert(object);
        }
    }

    pub(super) fn flush_mappings(stage: &Mutex<Self>) -> Result<()> {
        // Do not acquire file locks under the stage lock. A mapping may have
        // closed long before sync, leaving dirty data in the inode cache.
        let mut next = 0;
        loop {
            let (object, inode) = {
                let state = stage.lock();
                let Some(&id) = state.mapped.range(next..).next() else {
                    return Ok(());
                };
                (id, state.objects[&id].clone())
            };
            let pages = if let Some(local) = inode.downcast_ref::<WalInode>() {
                local.pages()?
            } else {
                let lower = inode.downcast_ref::<VirtioFsInode>().ok_or(Errno::EIO)?;
                stage.lock().baseline_pages(lower)?.1
            };
            pages.lock().flush_mapped(stage, inode.ino(), object)?;
            next = object + 1;
        }
    }

    fn baseline_object(&self, ino: u64) -> Result<u64> {
        self.baseline_objects
            .get(&ino)
            .copied()
            .ok_or_else(|| Error::new(Errno::EROFS))
    }

    pub(super) fn baseline_pages<'a>(
        &self,
        inode: &'a VirtioFsInode,
    ) -> Result<(u64, &'a Mutex<WalPages>)> {
        let object = self.baseline_object(inode.ino())?;
        let size = self.metadata(inode.ino())?.size;
        Ok((object, inode.wal_pages(size, &self.idle_pages)?))
    }

    pub(super) fn create(
        &mut self,
        fs: &Arc<VirtioFs>,
        parent: u64,
        name: &str,
        kind: InodeType,
        mode: InodeMode,
    ) -> Result<Arc<dyn Inode>> {
        let node = match kind {
            InodeType::File => WalNode::File(Mutex::new(WalPages::from_baseline(
                Weak::new(),
                0,
                self.idle_pages.clone(),
            )?)),
            InodeType::Dir => WalNode::Directory,
            InodeType::Socket => WalNode::Socket,
            _ => return Err(Error::new(Errno::EOPNOTSUPP)),
        };
        self.create_node(fs, parent, name, mode, node)
    }

    pub(super) fn create_node(
        &mut self,
        fs: &Arc<VirtioFs>,
        parent: u64,
        name: &str,
        mode: InodeMode,
        node: WalNode,
    ) -> Result<Arc<dyn Inode>> {
        let directory = self.directory(parent)?.id;
        self.check_entry_name(name)?;
        let thread = current_thread!();
        let credentials = thread
            .as_posix_thread()
            .ok_or_else(|| Error::new(Errno::EPERM))?
            .credentials();
        let owner = credentials.fsuid();
        let parent_attrs = self.metadata(parent)?;
        let group = if parent_attrs.mode.contains(InodeMode::S_ISGID) {
            parent_attrs.gid
        } else {
            credentials.fsgid()
        };
        let name = name.as_bytes().to_vec();
        let (mode, operation) = match &node {
            WalNode::Whiteout => (InodeMode::empty(), Operation::Whiteout { directory, name }),
            WalNode::Directory => {
                if mode.bits() & !0o3777 != 0 {
                    return_errno!(Errno::EOPNOTSUPP);
                }
                let mode = InodeMode::from_bits_truncate(mode.bits() & 0o3777)
                    | (parent_attrs.mode & InodeMode::S_ISGID);
                (
                    mode,
                    Operation::Mkdir {
                        directory,
                        name,
                        mode: mode.bits(),
                        owner: Some((owner.into(), group.into())),
                    },
                )
            }
            WalNode::File(_) => {
                if mode.bits() & !0o777 != 0 {
                    return_errno!(Errno::EOPNOTSUPP);
                }
                (
                    mode,
                    Operation::Create {
                        directory,
                        name,
                        mode: mode.bits(),
                        owner: Some((owner.into(), group.into())),
                    },
                )
            }
            WalNode::Fifo(_) => (
                mode,
                Operation::Fifo {
                    directory,
                    name,
                    mode: mode.bits(),
                    owner: (owner.into(), group.into()),
                },
            ),
            WalNode::Socket => (
                mode,
                Operation::Socket {
                    directory,
                    name,
                    mode: mode.bits(),
                    owner: (owner.into(), group.into()),
                },
            ),
            WalNode::Symlink(target) => {
                if target.is_empty() {
                    return_errno!(Errno::ENOENT);
                }
                if target.len() >= 4096 {
                    return_errno!(Errno::ENAMETOOLONG);
                }
                (
                    InodeMode::from_bits_truncate(0o777),
                    Operation::Symlink {
                        directory,
                        name,
                        target: target.clone(),
                        owner: (owner.into(), group.into()),
                    },
                )
            }
        };
        let Outcome::Created(object) = self.commit(operation)? else {
            unreachable!()
        };
        Ok(self.install_node(fs, parent, mode, node, object, owner, group))
    }

    #[allow(clippy::too_many_arguments)]
    fn install_node(
        &mut self,
        fs: &Arc<VirtioFs>,
        parent: u64,
        mode: InodeMode,
        node: WalNode,
        object: u64,
        owner: Uid,
        group: Gid,
    ) -> Arc<dyn Inode> {
        let ino = LOCAL_INO | object;
        let mut attrs = match &node {
            WalNode::Whiteout => {
                let mut attrs = Metadata::new_file(ino, mode, PAGE_SIZE, fs.container_device_id());
                attrs.type_ = InodeType::CharDevice;
                attrs.self_dev_id = device_id::DeviceId::from_encoded_u64(0);
                attrs
            }
            WalNode::Directory => {
                self.directories.insert(
                    ino,
                    Directory {
                        id: object + 1,
                        parent_ino: parent,
                    },
                );
                self.metadata.get_mut(&parent).unwrap().nr_hard_links += 1;
                Metadata::new_dir(ino, mode, PAGE_SIZE, fs.container_device_id())
            }
            WalNode::File(_) => Metadata::new_file(ino, mode, PAGE_SIZE, fs.container_device_id()),
            WalNode::Fifo(_) => {
                let mut attrs = Metadata::new_file(ino, mode, PAGE_SIZE, fs.container_device_id());
                attrs.type_ = InodeType::NamedPipe;
                attrs
            }
            WalNode::Socket => {
                let mut attrs = Metadata::new_file(ino, mode, PAGE_SIZE, fs.container_device_id());
                attrs.type_ = InodeType::Socket;
                attrs
            }
            WalNode::Symlink(target) => {
                let mut attrs =
                    Metadata::new_symlink(ino, mode, PAGE_SIZE, fs.container_device_id());
                attrs.size = target.len();
                attrs
            }
        };
        let inode = Arc::new(WalInode::new(
            fs,
            object,
            node,
            Arc::downgrade(&self.detached),
        ));
        attrs.uid = owner;
        attrs.gid = group;
        self.metadata.insert(inode.ino(), attrs);
        self.objects.insert(object, inode.clone());
        self.touch_directory(parent);
        inode
    }

    pub(super) fn write(
        stage: &Mutex<Self>,
        (ino, object): (u64, u64),
        pages: &mut WalPages,
        offset: usize,
        append: bool,
        reader: &mut VmReader,
        reservation: &mut WriteReservation<'_>,
    ) -> Result<usize> {
        if !reader.has_remain() {
            return Ok(0);
        }
        // The caller holds the file's page lock across all batches and truncation.
        let mut old_len = stage.lock().metadata(ino)?.size;
        let offset = if append { old_len } else { offset };
        let length = reader
            .remain()
            .min((MAX_FILE_BYTES as usize).saturating_sub(offset));
        if length == 0 {
            return_errno!(Errno::EFBIG);
        }
        let mut written = 0;
        while written < length {
            let chunk = (length - written).min(CHUNK_BYTES);
            let start = offset + written;
            let copied = match Self::write_chunk(
                stage,
                (ino, object),
                pages,
                start..start + chunk,
                old_len,
                reader,
                reservation,
            ) {
                Ok(copied) => copied,
                Err(error) if written == 0 => return Err(error),
                Err(_) => break,
            };
            written += copied;
            old_len = old_len.max(offset + written);
            if copied < chunk {
                break;
            }
        }
        Ok(written)
    }

    fn write_chunk(
        stage: &Mutex<Self>,
        (ino, object): (u64, u64),
        pages: &mut WalPages,
        range: core::ops::Range<usize>,
        old_len: usize,
        reader: &mut VmReader,
        reservation: &mut WriteReservation<'_>,
    ) -> Result<usize> {
        let offset = range.start;
        let length = range.len();
        let data = &mut reservation.payload;
        data.try_reserve_exact(length.saturating_sub(data.len()))
            .map_err(|_| Error::new(Errno::ENOMEM))?;
        data.resize(length, 0);
        // A failed page-cache preparation or journal append leaves this range unwritten.
        let mut source = reader.clone();
        let copied = match VmWriter::from(data.as_mut_slice())
            .to_fallible()
            .write_fallible(&mut source)
        {
            Ok(copied) | Err((_, copied @ 1..)) => copied,
            Err((error, 0)) => return Err(error.into()),
        };
        data.truncate(copied);
        let end = offset + copied;
        let touched = offset / PAGE_SIZE..end.div_ceil(PAGE_SIZE);
        let lease = pages.baseline.write_guard();
        let apply = pages.cache.prepare_file_write(offset..end, old_len, true)?;
        Self::publish_write(
            stage,
            (ino, object),
            &pages.baseline,
            offset..end,
            old_len,
            reservation,
            apply,
        )?;
        drop(lease);
        pages.baseline.remember_clean(touched.start, touched.len());
        reader.skip(copied);
        Ok(copied)
    }

    // Both mapped stores and ordinary writes must publish the same extent
    // before their new cache state can be observed.
    fn publish_write(
        stage: &Mutex<Self>,
        (ino, object): (u64, u64),
        baseline: &BaselineReader,
        range: core::ops::Range<usize>,
        old_len: usize,
        reservation: &mut WriteReservation<'_>,
        apply: impl FnOnce(&[u8]),
    ) -> Result<()> {
        let (offset, end) = (range.start, range.end);
        {
            // Preparation can fault or fetch old bytes. Recheck the link count
            // at commit because unlink can run during that I/O.
            let mut edits = baseline.edits.lock();
            let mut stage = stage.lock();
            let named = stage.metadata(ino)?.nr_hard_links != 0;
            let payload = stage.commit_write(named.then_some(object), offset, reservation)?;
            stage
                .idle_pages
                .journal
                .replace_extent(&mut edits, offset..end, payload);
            stage.update_size(ino, old_len.max(end), edits.allocated_pages());
        }
        apply(&reservation.payload);
        Ok(())
    }

    fn commit_write(
        &mut self,
        object: Option<u64>,
        offset: usize,
        reservation: &mut WriteReservation<'_>,
    ) -> Result<Payload> {
        if let Some(id) = object
            && let Some(payload) = reservation.replace_last(id, offset as u64)?
        {
            return Ok(payload);
        }
        let data = core::mem::take(&mut reservation.payload);
        let copied = data.len();
        let (op, payload_offset) = match object {
            Some(object) => (
                Operation::Write {
                    object,
                    offset: offset as u64,
                    data,
                },
                WRITE_PAYLOAD_OFFSET,
            ),
            None => (Operation::PrivateData { data }, PRIVATE_DATA_PAYLOAD_OFFSET),
        };
        let payload = self
            .idle_pages
            .journal
            .pin(payload_offset, copied, object, offset as u64);
        self.commit_with_reservation(op, Some(reservation))?;
        reservation.payload = self.writer.recycle_stream_payload();
        Ok(payload)
    }

    pub(super) fn resize(
        &mut self,
        ino: u64,
        object: u64,
        pages: &mut WalPages,
        size: usize,
    ) -> Result<()> {
        if size as u64 > MAX_FILE_BYTES {
            return_errno!(Errno::EFBIG);
        }
        let attrs = self.metadata(ino)?;
        let old_len = attrs.size;
        if old_len == size {
            return Ok(());
        }
        if attrs.nr_hard_links != 0 {
            self.commit(Operation::Resize {
                object,
                size: size as u64,
            })?;
        }
        let _lease = pages.baseline.write_guard();
        if size < old_len {
            pages.baseline.end.fetch_min(size, Ordering::AcqRel);
            self.idle_pages
                .journal
                .truncate_extents(&mut pages.baseline.edits.lock(), size);
            pages.cache.clear_resident_tail(size);
        }
        pages.cache.resize_from_backing(size, old_len).unwrap();
        self.update_size(ino, size, pages.baseline.edits.lock().allocated_pages());
        Ok(())
    }

    fn update_size(&mut self, ino: u64, size: usize, allocated_pages: usize) {
        let now = RealTimeCoarseClock::get().read_time();
        let sectors = if ino & LOCAL_INO != 0 {
            allocated_pages * (PAGE_SIZE / 512)
        } else {
            size.div_ceil(512)
        };
        self.edit_metadata(ino, |attrs| {
            attrs.size = size;
            attrs.nr_sectors_allocated = sectors;
            attrs.last_modify_at = now;
            attrs.last_meta_change_at = now;
        });
    }

    pub(super) fn readdir(
        &mut self,
        ino: u64,
        offset: usize,
        visitor: &mut dyn DirentVisitor,
    ) -> Result<usize> {
        let directory = self.directory(ino)?;
        let dots = [
            (".", ino, InodeType::Dir),
            ("..", directory.parent_ino, InodeType::Dir),
        ];
        let view = self.writer.view();
        let revision = view.record_count();
        let resume = self.readdir_hint.as_ref().filter(|hint| {
            hint.directory == directory.id && hint.revision == revision && hint.offset == offset
        });
        let skip = if resume.is_some() {
            0
        } else {
            offset.saturating_sub(dots.len())
        };
        let files = view
            .entries_from(directory.id, resume.map(|hint| hint.name.as_slice()))
            .skip(skip)
            .map(|(name, object)| {
                let inode = &self.objects[&object];
                (
                    core::str::from_utf8(name).unwrap(),
                    inode.ino(),
                    inode.type_(),
                )
            });
        let mut emitted = 0;
        for (name, ino, kind) in dots.into_iter().skip(offset).chain(files) {
            let i = offset + emitted;
            match visitor.visit(name, ino, kind, i + 1) {
                Ok(()) => emitted += 1,
                Err(error) => {
                    // The first rejected name is the next call's inclusive lower bound.
                    if i >= dots.len() {
                        let mut key = self.readdir_hint.take().map_or_else(Vec::new, |h| h.name);
                        key.clear();
                        if key.try_reserve(name.len()).is_ok() {
                            key.extend_from_slice(name.as_bytes());
                            self.readdir_hint = Some(ReaddirHint {
                                directory: directory.id,
                                revision,
                                offset: i,
                                name: key,
                            });
                        }
                    }
                    if emitted == 0 {
                        return Err(error);
                    }
                    break;
                }
            }
        }
        Ok(emitted)
    }

    fn check_entry_name(&self, name: &str) -> Result<()> {
        if self.writer.view().reserved_name(name.as_bytes()) {
            return_errno!(Errno::EINVAL);
        }
        Ok(())
    }

    pub(super) fn link(&mut self, parent: u64, name: &str, source: &Arc<dyn Inode>) -> Result<()> {
        self.check_entry_name(name)?;
        if source.type_() == InodeType::Dir {
            return_errno!(Errno::EPERM);
        }
        if source.type_() != InodeType::File {
            return_errno!(Errno::EOPNOTSUPP);
        }
        let ino = source.ino();
        let object = self.object_id(ino)?;
        let inode = self.objects.get(&object).ok_or(Errno::ENOENT)?;
        if !Arc::ptr_eq(inode, source) {
            return_errno!(Errno::EXDEV);
        }
        self.commit(Operation::Link {
            directory: self.directory(parent)?.id,
            name: name.as_bytes().to_vec(),
            object,
        })?;
        let attrs = self.metadata.get_mut(&ino).unwrap();
        attrs.nr_hard_links += 1;
        attrs.last_meta_change_at = RealTimeCoarseClock::get().read_time();
        self.touch_directory(parent);
        Ok(())
    }

    pub(super) fn unlink(&mut self, parent: u64, name: &str) -> Result<()> {
        if self.lookup(parent, name)?.type_() == InodeType::Dir {
            return_errno!(Errno::EISDIR);
        }
        self.commit(Operation::Unlink {
            directory: self.directory(parent)?.id,
            name: name.as_bytes().to_vec(),
        })?;
        self.touch_directory(parent);
        Ok(())
    }

    fn touch_directory(&mut self, ino: u64) {
        let now = RealTimeCoarseClock::get().read_time();
        let attrs = self.metadata.get_mut(&ino).unwrap();
        attrs.last_modify_at = now;
        attrs.last_meta_change_at = now;
    }

    fn object_id(&self, ino: u64) -> Result<u64> {
        Ok(if let Some(directory) = self.directories.get(&ino) {
            directory.id - 1
        } else if ino & LOCAL_INO != 0 {
            ino & !LOCAL_INO
        } else {
            self.objects
                .iter()
                .find(|(_, entry)| entry.ino() == ino)
                .map(|(id, _)| *id)
                .ok_or_else(|| Error::new(Errno::ENOENT))?
        })
    }

    pub(super) fn set_times(
        &mut self,
        ino: u64,
        atime: Option<Duration>,
        mtime: Option<Duration>,
        ctime: Duration,
    ) -> Result<()> {
        let attrs = self.metadata(ino)?;
        if !matches!(
            attrs.type_,
            InodeType::File
                | InodeType::Dir
                | InodeType::Socket
                | InodeType::NamedPipe
                | InodeType::SymLink
        ) {
            return_errno!(Errno::EOPNOTSUPP);
        }
        let atime = atime.unwrap_or(attrs.last_access_at);
        let mtime = mtime.unwrap_or(attrs.last_modify_at);
        if attrs.nr_hard_links != 0 {
            self.commit(Operation::SetTimes {
                object: self.object_id(ino)?,
                atime,
                mtime,
            })?;
        }
        self.edit_metadata(ino, |attrs| {
            attrs.last_access_at = atime;
            attrs.last_modify_at = mtime;
            attrs.last_meta_change_at = ctime;
        });
        Ok(())
    }

    pub(super) fn chown(&mut self, ino: u64, uid: Option<Uid>, gid: Option<Gid>) -> Result<()> {
        let attrs = self.metadata(ino)?;
        if !matches!(
            attrs.type_,
            InodeType::File | InodeType::Dir | InodeType::Socket | InodeType::NamedPipe
        ) {
            return_errno!(Errno::EOPNOTSUPP);
        }
        let thread = current_thread!();
        let posix = thread
            .as_posix_thread()
            .ok_or_else(|| Error::new(Errno::EPERM))?;
        let creds = posix.credentials();
        if creds.fsuid() != attrs.uid
            || uid.is_some_and(|id| id != attrs.uid)
            || gid.is_some_and(|id| id != attrs.gid && !creds.in_group(id))
        {
            lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
                UserNamespace::get_init_singleton().as_ref(),
                posix,
                CapSet::CHOWN,
            ))?;
        }
        let uid = uid.unwrap_or(attrs.uid);
        let gid = gid.unwrap_or(attrs.gid);
        let mut mode = attrs.mode;
        if attrs.type_ == InodeType::File {
            mode.remove(InodeMode::S_ISUID);
            if mode.contains(InodeMode::S_IXGRP) {
                mode.remove(InodeMode::S_ISGID);
            }
        }
        self.set_attrs(ino, uid, gid, mode)
    }

    pub(super) fn chmod(&mut self, ino: u64, mut mode: InodeMode) -> Result<()> {
        let attrs = self.metadata(ino)?;
        let thread = current_thread!();
        let posix = thread
            .as_posix_thread()
            .ok_or_else(|| Error::new(Errno::EPERM))?;
        let creds = posix.credentials();
        let capable = |cap| {
            lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
                UserNamespace::get_init_singleton().as_ref(),
                posix,
                cap,
            ))
        };
        if creds.fsuid() != attrs.uid {
            capable(CapSet::FOWNER)?;
        }
        if mode.contains(InodeMode::S_ISGID)
            && !creds.in_group(attrs.gid)
            && capable(CapSet::FSETID).is_err()
        {
            mode.remove(InodeMode::S_ISGID);
        }
        if mode.bits()
            & !(if attrs.type_ == InodeType::Dir {
                0o3777
            } else {
                0o777
            })
            != 0
        {
            return_errno!(Errno::EINVAL);
        }
        self.set_attrs(ino, attrs.uid, attrs.gid, mode)
    }

    fn set_attrs(&mut self, ino: u64, uid: Uid, gid: Gid, mode: InodeMode) -> Result<()> {
        let attrs = self.metadata(ino)?;
        if !matches!(
            attrs.type_,
            InodeType::File | InodeType::Dir | InodeType::Socket | InodeType::NamedPipe
        ) {
            return_errno!(Errno::EINVAL);
        }
        if attrs.nr_hard_links != 0 {
            self.commit(Operation::SetAttrs {
                object: self.object_id(ino)?,
                uid: uid.into(),
                gid: gid.into(),
                mode: mode.bits(),
            })?;
        }
        let now = RealTimeCoarseClock::get().read_time();
        self.edit_metadata(ino, |attrs| {
            attrs.uid = uid;
            attrs.gid = gid;
            attrs.mode = mode;
            attrs.last_meta_change_at = now;
        });
        Ok(())
    }

    pub(super) fn rmdir(&mut self, parent: u64, name: &str) -> Result<()> {
        self.commit(Operation::Rmdir {
            directory: self.directory(parent)?.id,
            name: name.as_bytes().to_vec(),
        })?;
        self.metadata.get_mut(&parent).unwrap().nr_hard_links -= 1;
        self.touch_directory(parent);
        Ok(())
    }

    pub(super) fn rename_to(
        &mut self,
        fs: &Arc<VirtioFs>,
        from_parent: u64,
        from: &str,
        new_dir: &Dentry,
        to: &str,
        mode: RenameMode,
    ) -> Result<()> {
        let owner: Arc<dyn FileSystem> = fs.clone();
        if !Arc::ptr_eq(&owner, &new_dir.inode().fs()) {
            return_errno!(Errno::EXDEV);
        }
        let to_parent = new_dir.inode().ino();
        let from_directory = self.directory(from_parent)?.id;
        let to_directory = self.directory(to_parent)?.id;
        let from = from.as_bytes().to_vec();
        self.check_entry_name(to)?;
        let to = to.as_bytes().to_vec();
        let exchanged = mode == RenameMode::Exchange;
        let whiteout = (mode == RenameMode::Whiteout).then(|| self.writer.view().next_object());
        let op = if exchanged {
            Operation::Exchange {
                from_directory,
                from,
                to_directory,
                to,
            }
        } else {
            Operation::Rename {
                from_directory,
                from,
                to_directory,
                to,
                replace: mode != RenameMode::NoReplace,
                whiteout,
            }
        };
        let outcome = self.commit(op)?;
        if let Outcome::Renamed { object, replaced } = outcome {
            if let Some(id) = whiteout {
                self.install_node(
                    fs,
                    from_parent,
                    InodeMode::empty(),
                    WalNode::Whiteout,
                    id,
                    Uid::new(0),
                    Gid::new(0),
                );
            } else {
                self.touch_directory(from_parent);
            }
            if to_parent != from_parent {
                self.touch_directory(to_parent);
            }
            let ino = self.objects[&object].ino();
            self.metadata.get_mut(&ino).unwrap().last_meta_change_at =
                RealTimeCoarseClock::get().read_time();
            if let Some(dir) = self.directories.get_mut(&ino) {
                dir.parent_ino = to_parent;
                self.metadata.get_mut(&from_parent).unwrap().nr_hard_links -= 1;
                if exchanged || replaced.is_none() {
                    self.metadata.get_mut(&to_parent).unwrap().nr_hard_links += 1;
                }
            }
            if exchanged && let Some(other) = replaced {
                let ino = self.objects[&other].ino();
                self.metadata.get_mut(&ino).unwrap().last_meta_change_at =
                    RealTimeCoarseClock::get().read_time();
                if let Some(dir) = self.directories.get_mut(&ino) {
                    dir.parent_ino = from_parent;
                    self.metadata.get_mut(&to_parent).unwrap().nr_hard_links -= 1;
                    self.metadata.get_mut(&from_parent).unwrap().nr_hard_links += 1;
                }
            }
        }
        Ok(())
    }

    fn xattr_target(&self, ino: u64) -> Result<XattrTarget> {
        let attrs = self.metadata(ino)?;
        match attrs.type_ {
            InodeType::Dir => Ok(XattrTarget::Directory(self.directory(ino)?.id)),
            InodeType::File if attrs.nr_hard_links == 0 => {
                let detached = self.detached.lock();
                Ok(XattrTarget::Detached(
                    detached.get(&ino).ok_or(Errno::ENOENT)?.xattrs.clone(),
                ))
            }
            InodeType::File if ino & LOCAL_INO != 0 => Ok(XattrTarget::File(ino & !LOCAL_INO)),
            InodeType::File => Ok(XattrTarget::File(self.baseline_object(ino)?)),
            _ => return_errno!(Errno::EOPNOTSUPP),
        }
    }

    pub(super) fn get_xattr(&self, ino: u64, name: &str, out: &mut VmWriter) -> Result<usize> {
        let target = self.xattr_target(ino)?;
        target.check_name(name.as_bytes())?;
        let value = target
            .entries(self.writer.view())
            .get(name.as_bytes())
            .ok_or(Errno::ENODATA)?;
        if out.avail() != 0 {
            if out.avail() < value.len() {
                return_errno!(Errno::ERANGE);
            }
            out.write_fallible(&mut VmReader::from(value.as_slice()))?;
        }
        Ok(value.len())
    }

    pub(super) fn list_xattr(&self, ino: u64, out: &mut VmWriter) -> Result<usize> {
        if self.metadata(ino)?.type_ == InodeType::SymLink {
            return Ok(0);
        }
        let target = self.xattr_target(ino)?;
        let attrs = target.entries(self.writer.view());
        let len = attrs.keys().map(|k| k.len() + 1).sum();
        if out.avail() == 0 {
            return Ok(len);
        }
        if out.avail() < len {
            return_errno!(Errno::ERANGE);
        }
        for key in attrs.keys() {
            out.write_fallible(&mut VmReader::from(key.as_slice()))?;
            out.write_fallible(&mut VmReader::from(&[0][..]))?;
        }
        Ok(len)
    }

    pub(super) fn set_xattr(
        &mut self,
        ino: u64,
        name: &str,
        input: Option<&mut VmReader>,
        flags: crate::fs::vfs::xattr::XattrSetFlags,
    ) -> Result<()> {
        use crate::fs::vfs::xattr::XattrSetFlags;
        let target = self.xattr_target(ino)?;
        target.check_name(name.as_bytes())?;
        let exists = target
            .entries(self.writer.view())
            .contains_key(name.as_bytes());
        if exists && flags.contains(XattrSetFlags::CREATE_ONLY) {
            return_errno!(Errno::EEXIST);
        }
        if !exists && (input.is_none() || flags.contains(XattrSetFlags::REPLACE_ONLY)) {
            return_errno!(Errno::ENODATA);
        }
        let value = if let Some(input) = input {
            let limit = if matches!(target, XattrTarget::Directory(_)) {
                256
            } else {
                FILE_XATTR_MAX
            };
            if input.remain() > limit {
                return_errno!(Errno::E2BIG);
            }
            let mut bytes = vec![0; input.remain()];
            input.read_fallible(&mut VmWriter::from(bytes.as_mut_slice()))?;
            Some(bytes)
        } else {
            None
        };
        let name = name.as_bytes().to_vec();
        match target {
            XattrTarget::Directory(directory) => {
                self.commit(Operation::DirectoryXattr {
                    directory,
                    name,
                    value,
                })?;
            }
            XattrTarget::File(object) => {
                self.commit(Operation::FileXattr {
                    object,
                    name,
                    value,
                })?;
            }
            XattrTarget::Detached(attrs) => {
                let mut attrs = attrs.as_deref().cloned().unwrap_or_default();
                if let Some(value) = value {
                    attrs.insert(name, value);
                } else {
                    attrs.remove(&name);
                }
                self.detached.lock().get_mut(&ino).unwrap().xattrs = Some(Arc::new(attrs));
            }
        }
        let now = RealTimeCoarseClock::get().read_time();
        self.edit_metadata(ino, |attrs| attrs.last_meta_change_at = now);
        Ok(())
    }

    fn commit(&mut self, op: Operation) -> Result<Outcome> {
        self.commit_with_reservation(op, None)
    }

    fn commit_with_reservation(
        &mut self,
        op: Operation,
        reservation: Option<&mut WriteReservation<'_>>,
    ) -> Result<Outcome> {
        let exchange = matches!(op, Operation::Exchange { .. });
        let result = self.writer.commit_stream(op, |frame| {
            match reservation {
                Some(reservation) => reservation.append(frame),
                None => self.idle_pages.journal.append(frame),
            }
            .map_err(StageError::Kernel)
        });
        let outcome = result.map_err(|err| match err {
            StageError::Kernel(error) => error,
            StageError::Wire(WireError::Capacity | WireError::State(NamespaceError::Full)) => {
                Error::new(Errno::ENOSPC)
            }
            StageError::Wire(WireError::State(NamespaceError::Missing)) => {
                Error::new(Errno::ENOENT)
            }
            StageError::Wire(WireError::State(NamespaceError::Exists)) => Error::new(Errno::EEXIST),
            StageError::Wire(WireError::State(NamespaceError::IsDir)) => Error::new(Errno::EISDIR),
            StageError::Wire(WireError::State(NamespaceError::NotDir)) => {
                Error::new(Errno::ENOTDIR)
            }
            StageError::Wire(WireError::State(NamespaceError::NotEmpty)) => {
                Error::new(Errno::ENOTEMPTY)
            }
            StageError::Wire(WireError::State(NamespaceError::UnknownDirectory)) => {
                Error::new(Errno::ENOENT)
            }
            StageError::Wire(_) => Error::new(Errno::EINVAL),
        })?;
        if let Outcome::Unlinked(object)
        | Outcome::Renamed {
            replaced: Some(object),
            ..
        } = outcome
            && !exchange
        {
            let inode = &self.objects[&object];
            let attrs = self.metadata.get_mut(&inode.ino()).unwrap();
            attrs.nr_hard_links = if inode.type_() == InodeType::Dir {
                0
            } else {
                attrs.nr_hard_links - 1
            };
            attrs.last_meta_change_at = RealTimeCoarseClock::get().read_time();
            // Open files and private mappings own the detached inode independently.
            if attrs.nr_hard_links == 0 && inode.ino() & LOCAL_INO != 0 {
                let ino = inode.ino();
                let attrs = self.metadata.remove(&ino).unwrap();
                let directory = self.directories.remove(&ino);
                let xattrs = self.writer.take_unlinked_xattrs(object).map(Arc::new);
                self.detached.lock().insert(
                    ino,
                    DetachedInode {
                        attrs,
                        directory,
                        xattrs,
                    },
                );
                self.objects.remove(&object);
                self.mapped.remove(&object);
            }
        }
        Ok(outcome)
    }
}

enum StageError {
    Kernel(Error),
    Wire(WireError),
}

impl From<WireError> for StageError {
    fn from(error: WireError) -> Self {
        Self::Wire(error)
    }
}
