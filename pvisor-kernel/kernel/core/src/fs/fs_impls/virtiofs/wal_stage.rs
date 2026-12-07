// SPDX-License-Identifier: MPL-2.0

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use aster_fuse::{
    EntryReply, FUSE_ROOT_ID, FuseInitFlags, FuseNodeId, ReadReq,
    ops::read_index::ReaddirplusOperation,
};
use aster_virtio::device::filesystem::device::AttrVersion;
use core::sync::atomic::{AtomicUsize, Ordering};
use io_util::batch::IoBatch;
use ostd::mm::io::util::HasVmReaderWriter;

use super::{
    fs::VirtioFs,
    inode::{VirtioFsInode, metadata_from_attr},
    open_handle::OpenHandles,
    wal_file::{LOCAL_INO, WalInode, WalNode},
    wal_namespace::{
        CHUNK_BYTES, Error as NamespaceError, MAX_FILE_BYTES, Namespace, Operation, Outcome,
        wire::{WireError, Writer},
    },
    wal_stream::{Extents, Journal},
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
    time::clocks::RealTimeCoarseClock,
    vm::page_cache::{LockedCachePage, PageCache, PageCacheBackend, PageRun, Vmo},
};

const ROOT: u64 = 1;
const MAX_ENTRIES: usize = 4096;
const CAPACITY: usize = 1024 * 1024;
const IMPORT_BYTES: u32 = 64 * 1024;
pub(super) const TAG: &str = "pvisor-wal-stage";

pub(super) fn config() -> Option<(u64, u64, bool)> {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    return crate::device::wal_stage_config();
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    None
}

pub(super) struct WalStage {
    writer: Writer,
    checkpoint: bool,
    objects: BTreeMap<u64, Arc<dyn Inode>>,
    dirty_pages: usize,
    pub(super) idle_pages: IdlePages,
    baseline_objects: BTreeMap<u64, u64>,
    directories: BTreeMap<u64, Directory>,
    metadata: BTreeMap<u64, Metadata>,
}

struct Directory {
    id: u64,
    parent_ino: u64,
}

pub(super) type IdlePages = Arc<WalCache>;
pub(super) struct WalCache {
    queue: Mutex<lru::LruCache<(usize, usize), Weak<BaselineReader>>>,
    journal: Option<Mutex<Journal>>,
}

pub(super) struct PageLease {
    reader: Arc<BaselineReader>,
    writing: bool,
}

impl Drop for PageLease {
    fn drop(&mut self) {
        if self.writing {
            self.reader.writing.store(false, Ordering::Release);
        } else {
            self.reader.leases.fetch_sub(1, Ordering::Release);
        }
    }
}

pub(super) struct BaselineReader {
    edits: Mutex<Extents>,
    weak_self: Weak<Self>,
    leases: AtomicUsize,
    writing: core::sync::atomic::AtomicBool,
    inode: Weak<VirtioFsInode>,
    end: AtomicUsize,
    handles: OpenHandles,
    cache: spin::Once<Weak<Vmo>>,
    idle: IdlePages,
}

impl BaselineReader {
    fn fill(&self, first: usize, pages: &[LockedCachePage]) -> Result<()> {
        let start = first * PAGE_SIZE;
        let end = start + pages.len() * PAGE_SIZE;
        let edits = self.edits.lock();
        if let Some(journal) = &self.idle.journal
            && edits.overlaps(start..end)
        {
            let journal = journal.lock();
            let mut buf = Vec::new();
            buf.try_reserve_exact(end - start)
                .map_err(|_| Error::new(Errno::ENOMEM))?;
            buf.resize(end - start, 0);
            let mut pos = start;
            for (range, source) in edits.parts(start..end) {
                self.read_original(pos, &mut buf[pos - start..range.start - start])?;
                journal.read(source, &mut buf[range.start - start..range.end - start])?;
                pos = range.end;
            }
            self.read_original(pos, &mut buf[pos - start..])?;
            let mut src = VmReader::from(buf.as_slice());
            for page in pages {
                page.writer().write(&mut src);
                page.set_up_to_date();
            }
            drop(journal);
            drop(edits);
            self.remember_clean(first, pages.len());
            return Ok(());
        }
        drop(edits);
        self.fill_original(first, pages)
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
            idle.put(
                (self.weak_self.as_ptr() as usize, idx),
                self.weak_self.clone(),
            );
        }
        let attempts = idle.len().min(16);
        for _ in 0..attempts {
            if idle.len() <= CAPACITY / PAGE_SIZE {
                break;
            }
            let (key, owner) = idle.pop_lru().unwrap();
            let idx = key.1;
            if let Some(owner) = owner.upgrade()
                && (owner.writing.load(Ordering::Acquire)
                    || (owner.leases.load(Ordering::Acquire) != 0
                        && idx * PAGE_SIZE < owner.end.load(Ordering::Acquire))
                    || owner
                        .cache
                        .get()
                        .and_then(Weak::upgrade)
                        .is_some_and(|v| !v.reclaim_clean_page(idx)))
            {
                idle.put(key, Arc::downgrade(&owner));
            }
        }
    }
}

impl PageCacheBackend for BaselineReader {
    fn read_page_async(&self, idx: usize, page: LockedCachePage, _: &mut IoBatch) -> Result<()> {
        self.fill(idx, core::slice::from_ref(&page))
    }

    fn read_pages_async(&self, mut pages: PageRun<'_>, _: &mut IoBatch) -> Result<()> {
        while pages.len() != 0 {
            let first = pages.start_idx();
            let batch: smallvec::SmallVec<[_; CHUNK_BYTES / PAGE_SIZE]> =
                (&mut pages).take(CHUNK_BYTES / PAGE_SIZE).collect();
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
    dirty: BTreeSet<usize>,
    baseline: Option<Arc<BaselineReader>>,
}

impl WalPages {
    fn new() -> Result<Self> {
        Ok(Self {
            cache: PageCache::new_anon(0)?,
            dirty: BTreeSet::new(),
            baseline: None,
        })
    }

    pub(super) fn from_baseline(
        inode: Weak<VirtioFsInode>,
        size: usize,
        idle: IdlePages,
    ) -> Result<Self> {
        let reader = Arc::new_cyclic(|weak| BaselineReader {
            edits: Mutex::new(Extents::default()),
            weak_self: weak.clone(),
            writing: core::sync::atomic::AtomicBool::new(false),
            leases: AtomicUsize::new(0),
            inode,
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
            dirty: BTreeSet::new(),
            baseline: Some(reader),
        })
    }

    fn lease(&self, writing: bool) -> Option<PageLease> {
        let reader = self.baseline.as_ref()?;
        let _guard = reader.idle.queue.lock();
        if writing {
            reader.writing.store(true, Ordering::Relaxed);
        } else {
            reader.leases.fetch_add(1, Ordering::Relaxed);
        }
        Some(PageLease {
            reader: reader.clone(),
            writing,
        })
    }

    pub(super) fn resident_lease(&self) -> Option<PageLease> {
        let lease = self.lease(false)?;
        let count = lease.reader.end.load(Ordering::Acquire).div_ceil(PAGE_SIZE);
        (count <= CAPACITY / PAGE_SIZE
            && (0..count).all(|idx| self.cache.as_vmo().page_is_ready(idx)))
        .then_some(lease)
    }

    pub(super) fn read_immutable_file(
        &mut self,
        inode: &VirtioFsInode,
        size: usize,
        credentials: (u32, u32, u32),
    ) -> Result<bool> {
        let reader = self.baseline.as_ref().unwrap();
        if size == 0
            || size > PAGE_SIZE
            || reader.edits.lock().overlaps(0..size)
            || reader.end.load(Ordering::Acquire) != size
            || self.cache.as_vmo().page_is_ready(0)
        {
            return Ok(false);
        }
        let fs = inode.fs_ref();
        let session = fs.session();
        let buf = session.alloc_read_buf(size)?;
        session.read_immutable_file(inode.nodeid(), size as u32, buf.clone(), credentials)?;
        self.cache.seed_first_page(buf.reader()?.limit(size))?;
        reader.remember_clean(0, 1);
        Ok(true)
    }

    pub(super) fn bind(&self, handle: &Arc<super::open_handle::VirtioFsOpenHandle>) {
        self.baseline.as_ref().unwrap().handles.insert(handle);
    }

    pub(super) fn vmo(&self) -> Arc<Vmo> {
        self.cache.as_vmo().clone()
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
        Ok(copied)
    }
}

impl WalStage {
    pub(super) fn load(
        fs: &Arc<VirtioFs>,
        root: &Arc<VirtioFsInode>,
        (baseline, generation, checkpoint): (u64, u64, bool),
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
        let journal = ostd::boot::boot_info()
            .kernel_cmdline
            .split_ascii_whitespace()
            .take_while(|arg| *arg != "--")
            .any(|arg| arg == "pvisor_wal_stream=1")
            .then(|| Mutex::new(Journal::new(fs.session().clone())));
        let mut namespace = Namespace::new(
            baseline,
            generation,
            directories.values().map(|dir| dir.id).collect(),
            entries,
            if journal.is_some() {
                usize::MAX
            } else {
                CAPACITY
            },
        )
        .map_err(|_| Error::new(Errno::EINVAL))?;
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        if ostd::boot::boot_info()
            .kernel_cmdline
            .split_ascii_whitespace()
            .take_while(|a| *a != "--")
            .any(|a| a == "PVISOR_ROOT_WAL=1")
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
        Ok(Self {
            writer: Writer::new(namespace, CAPACITY),
            checkpoint,
            objects,
            dirty_pages: 0,
            idle_pages: Arc::new(WalCache {
                queue: Mutex::new(lru::LruCache::unbounded()),
                journal,
            }),
            baseline_objects,
            directories,
            metadata,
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

    fn directory(&self, ino: u64) -> Result<&Directory> {
        self.directories
            .get(&ino)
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
            .ok_or_else(|| Error::new(Errno::EIO))
    }

    pub(super) fn can_write_baseline(&self, ino: u64) -> bool {
        self.baseline_objects.contains_key(&ino)
    }

    fn baseline_object(&self, ino: u64) -> Result<u64> {
        self.baseline_objects
            .get(&ino)
            .copied()
            .ok_or_else(|| Error::new(Errno::EROFS))
    }

    pub(super) fn write_baseline(
        &mut self,
        inode: &VirtioFsInode,
        offset: usize,
        append: bool,
        reader: &mut VmReader,
    ) -> Result<usize> {
        if !reader.has_remain() {
            return Ok(0);
        }
        let object = self.baseline_object(inode.ino())?;
        let old_size = self.metadata(inode.ino())?.size;
        let mut pages = inode.wal_pages(old_size, &self.idle_pages)?.lock();
        self.write(object, &mut pages, offset, append, reader)
    }

    pub(super) fn resize_baseline(&mut self, inode: &VirtioFsInode, size: usize) -> Result<()> {
        let object = self.baseline_object(inode.ino())?;
        let old_size = self.metadata(inode.ino())?.size;
        self.resize(
            object,
            &mut inode.wal_pages(old_size, &self.idle_pages)?.lock(),
            size,
        )
    }

    pub(super) fn read_baseline(
        &self,
        inode: &VirtioFsInode,
        offset: usize,
        writer: &mut VmWriter,
    ) -> Result<usize> {
        let size = self.metadata(inode.ino())?.size;
        inode
            .wal_pages(size, &self.idle_pages)?
            .lock()
            .read(size, offset, writer)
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
            InodeType::File => WalNode::File(Mutex::new(if self.idle_pages.journal.is_some() {
                WalPages::from_baseline(Weak::new(), 0, self.idle_pages.clone())?
            } else {
                WalPages::new()?
            })),
            InodeType::Dir => WalNode::Directory,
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
                let mode = InodeMode::from_bits_truncate(mode.bits() & 0o777);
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
                    },
                )
            }
        };
        let Outcome::Created(object) = self.commit(operation)? else {
            unreachable!()
        };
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
            WalNode::Symlink(target) => {
                let mut attrs =
                    Metadata::new_symlink(ino, mode, PAGE_SIZE, fs.container_device_id());
                attrs.size = target.len();
                attrs
            }
        };
        let inode = Arc::new(WalInode::new(fs, object, node));
        attrs.uid = owner;
        attrs.gid = group;
        self.metadata.insert(inode.ino(), attrs);
        self.objects.insert(object, inode.clone());
        self.touch_directory(parent);
        Ok(inode)
    }

    pub(super) fn write(
        &mut self,
        object: u64,
        pages: &mut WalPages,
        offset: usize,
        append: bool,
        reader: &mut VmReader,
    ) -> Result<usize> {
        if !reader.has_remain() {
            return Ok(0);
        }
        let old_len = self.metadata(self.objects[&object].ino())?.size;
        let offset = if append { old_len } else { offset };
        let length = reader
            .remain()
            .min(CHUNK_BYTES)
            .min((MAX_FILE_BYTES as usize).saturating_sub(offset));
        if length == 0 {
            return_errno!(Errno::EFBIG);
        }
        let mut data = Vec::new();
        data.try_reserve_exact(length)
            .map_err(|_| Error::new(Errno::ENOMEM))?;
        data.resize(length, 0);
        let copied = match VmWriter::from(data.as_mut_slice())
            .to_fallible()
            .write_fallible(reader)
        {
            Ok(copied) | Err((_, copied @ 1..)) => copied,
            Err((error, 0)) => return Err(error.into()),
        };
        data.truncate(copied);
        let end = offset + copied;
        let touched = offset / PAGE_SIZE..end.div_ceil(PAGE_SIZE);
        let payload = self
            .idle_pages
            .journal
            .as_ref()
            .map(|log| log.lock().len() + super::wal_namespace::wire::WRITE_PAYLOAD_OFFSET);
        let additional = if payload.is_none() {
            let count = touched
                .clone()
                .filter(|idx| !pages.dirty.contains(idx))
                .count();
            if self.dirty_pages + count > CAPACITY / PAGE_SIZE {
                return_errno!(Errno::ENOSPC);
            }
            count
        } else {
            0
        };
        let _lease = pages.lease(true);
        let apply = pages
            .cache
            .prepare_file_write(offset..end, old_len, payload.is_some())?;
        self.commit(Operation::Write {
            object,
            offset: offset as u64,
            data,
        })?;

        let Some(Operation::Write { data, .. }) =
            self.writer.view().records().last().map(|r| r.operation())
        else {
            unreachable!();
        };
        if let Some(source) = payload {
            pages
                .baseline
                .as_ref()
                .unwrap()
                .edits
                .lock()
                .replace(offset..end, source);
        }
        apply(data);
        drop(_lease);
        if payload.is_some() {
            pages
                .baseline
                .as_ref()
                .unwrap()
                .remember_clean(touched.start, touched.len());
        } else {
            pages.dirty.extend(touched);
            self.dirty_pages += additional;
        }
        self.update_size(object, old_len.max(end), pages);
        Ok(copied)
    }

    pub(super) fn resize(&mut self, object: u64, pages: &mut WalPages, size: usize) -> Result<()> {
        if size as u64 > MAX_FILE_BYTES {
            return_errno!(Errno::EFBIG);
        }
        let old_len = self.metadata(self.objects[&object].ino())?.size;
        if old_len == size {
            return Ok(());
        }
        self.commit(Operation::Resize {
            object,
            size: size as u64,
        })?;
        let _lease = pages.lease(true);
        if size < old_len {
            if let Some(reader) = &pages.baseline {
                reader.end.fetch_min(size, Ordering::AcqRel);
                reader.edits.lock().truncate(size);
            }
            pages.cache.clear_resident_tail(size);
            self.dirty_pages -= pages.dirty.split_off(&size.div_ceil(PAGE_SIZE)).len();
        }
        pages.cache.resize_from_backing(size, old_len).unwrap();
        self.update_size(object, size, pages);
        Ok(())
    }

    fn update_size(&mut self, object: u64, size: usize, pages: &WalPages) {
        let now = RealTimeCoarseClock::get().read_time();
        let attrs = self.metadata.get_mut(&self.objects[&object].ino()).unwrap();
        attrs.size = size;
        attrs.nr_sectors_allocated = if self.objects[&object].ino() & LOCAL_INO != 0 {
            pages.baseline.as_ref().map_or_else(
                || pages.dirty.len(),
                |pager| pager.edits.lock().allocated_pages(),
            ) * (PAGE_SIZE / 512)
        } else {
            size.div_ceil(512)
        };
        attrs.last_modify_at = now;
        attrs.last_meta_change_at = now;
    }

    pub(super) fn readdir(
        &self,
        ino: u64,
        offset: usize,
        visitor: &mut dyn DirentVisitor,
    ) -> Result<usize> {
        let directory = self.directory(ino)?;
        let dots = [
            (".", ino, InodeType::Dir),
            ("..", directory.parent_ino, InodeType::Dir),
        ];
        let files = self
            .writer
            .view()
            .entries(directory.id)
            .map(|(name, object)| {
                let inode = &self.objects[&object];
                (
                    core::str::from_utf8(name).unwrap(),
                    inode.ino(),
                    inode.type_(),
                )
            });
        let mut emitted = 0;
        for (i, (name, ino, kind)) in dots.into_iter().chain(files).enumerate().skip(offset) {
            match visitor.visit(name, ino, kind, i + 1) {
                Ok(()) => emitted += 1,
                Err(error) if emitted == 0 => return Err(error),
                Err(_) => break,
            }
        }
        Ok(emitted)
    }

    pub(super) fn link(&mut self, parent: u64, name: &str, source: &Arc<dyn Inode>) -> Result<()> {
        if source.type_() == InodeType::Dir {
            return_errno!(Errno::EPERM);
        }
        if source.type_() != InodeType::File {
            return_errno!(Errno::EOPNOTSUPP);
        }
        let ino = source.ino();
        let object = self.object_id(ino)?;
        if !self
            .objects
            .get(&object)
            .is_some_and(|inode| Arc::ptr_eq(inode, source))
        {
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

    pub(super) fn chown(&mut self, ino: u64, uid: Option<Uid>, gid: Option<Gid>) -> Result<()> {
        let attrs = self.metadata(ino)?;
        if !matches!(attrs.type_, InodeType::File | InodeType::Dir) {
            return_errno!(Errno::EOPNOTSUPP);
        }
        let thread = current_thread!();
        let posix = thread
            .as_posix_thread()
            .ok_or_else(|| Error::new(Errno::EPERM))?;
        let creds = posix.credentials();
        if creds.fsuid() != attrs.uid
            || uid.is_some_and(|id| id != attrs.uid)
            || gid.is_some_and(|id| {
                id != attrs.gid && id != creds.fsgid() && !creds.groups().contains(&id)
            })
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
            && creds.fsgid() != attrs.gid
            && !creds.groups().contains(&attrs.gid)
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
        self.commit(Operation::SetAttrs {
            object: self.object_id(ino)?,
            uid: uid.into(),
            gid: gid.into(),
            mode: mode.bits(),
        })?;
        let attrs = self.metadata.get_mut(&ino).unwrap();
        attrs.uid = uid;
        attrs.gid = gid;
        attrs.mode = mode;
        attrs.last_meta_change_at = RealTimeCoarseClock::get().read_time();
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
        let to = to.as_bytes().to_vec();
        let exchanged = mode == RenameMode::Exchange;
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
                replace: mode == RenameMode::Replace,
            }
        };
        let outcome = self.commit(op)?;
        if let Outcome::Renamed { object, replaced } = outcome {
            self.touch_directory(from_parent);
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

    pub(super) fn get_dir_xattr(&self, ino: u64, name: &str, out: &mut VmWriter) -> Result<usize> {
        if !Namespace::supported_directory_xattr(name.as_bytes()) {
            return_errno!(Errno::EOPNOTSUPP);
        }
        let dir = self.directory(ino)?.id;
        let (_, value) = self
            .writer
            .view()
            .directory_xattrs(dir)
            .find(|(key, _)| *key == name.as_bytes())
            .ok_or(Errno::ENODATA)?;
        if out.avail() != 0 {
            if out.avail() < value.len() {
                return_errno!(Errno::ERANGE);
            }
            out.write_fallible(&mut VmReader::from(value))?;
        }
        Ok(value.len())
    }

    pub(super) fn list_dir_xattr(
        &self,
        ino: u64,
        ns: crate::fs::vfs::xattr::XattrNamespace,
        out: &mut VmWriter,
    ) -> Result<usize> {
        if !ns.is_user() {
            return Ok(0);
        }
        let directory = self.directory(ino)?.id;
        let view = self.writer.view();
        let len = view
            .directory_xattrs(directory)
            .map(|(k, _)| k.len() + 1)
            .sum();
        if out.avail() == 0 {
            return Ok(len);
        }
        if out.avail() < len {
            return_errno!(Errno::ERANGE);
        }
        for (key, _) in view.directory_xattrs(directory) {
            out.write_fallible(&mut VmReader::from(key))?;
            out.write_fallible(&mut VmReader::from(&[0][..]))?;
        }
        Ok(len)
    }

    pub(super) fn set_dir_xattr(
        &mut self,
        ino: u64,
        name: &str,
        input: Option<&mut VmReader>,
        flags: crate::fs::vfs::xattr::XattrSetFlags,
    ) -> Result<()> {
        use crate::fs::vfs::xattr::XattrSetFlags;
        if !Namespace::supported_directory_xattr(name.as_bytes()) {
            return_errno!(Errno::EOPNOTSUPP);
        }
        let directory = self.directory(ino)?.id;
        let exists = self
            .writer
            .view()
            .directory_xattrs(directory)
            .any(|(key, _)| key == name.as_bytes());
        if exists && flags.contains(XattrSetFlags::CREATE_ONLY) {
            return_errno!(Errno::EEXIST);
        }
        if !exists && (input.is_none() || flags.contains(XattrSetFlags::REPLACE_ONLY)) {
            return_errno!(Errno::ENODATA);
        }
        let value = if let Some(input) = input {
            if input.remain() > 256 {
                return_errno!(Errno::E2BIG);
            }
            let mut bytes = vec![0; input.remain()];
            input.read_fallible(&mut VmWriter::from(bytes.as_mut_slice()))?;
            Some(bytes)
        } else {
            None
        };
        self.commit(Operation::DirectoryXattr {
            directory,
            name: name.as_bytes().to_vec(),
            value,
        })?;
        Ok(())
    }

    pub(super) fn sync_file(&self) -> Result<()> {
        if !self.checkpoint {
            return_errno!(Errno::EOPNOTSUPP);
        }
        Ok(())
    }

    pub(super) fn sync_fs(&mut self) -> Result<()> {
        self.sync_file()?;
        if let Some(journal) = &self.idle_pages.journal {
            let mut journal = journal.lock();
            journal.checkpoint()?;
            return journal.materialize_root();
        }
        self.writer.checkpoint(publish)
    }

    fn commit(&mut self, op: Operation) -> Result<Outcome> {
        let exchange = matches!(op, Operation::Exchange { .. });
        let result = if let Some(journal) = &self.idle_pages.journal {
            self.writer.commit_stream(op, |frame| {
                journal.lock().append(frame).map_err(StageError::Kernel)
            })
        } else if self.checkpoint {
            self.writer.commit(op).map_err(StageError::Wire)
        } else {
            self.writer.commit_with(op, |offset, bytes| {
                publish(offset, bytes).map_err(StageError::Kernel)
            })
        };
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

fn publish(offset: usize, bytes: &[u8]) -> Result<()> {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    return crate::device::publish_wal_bytes(offset, bytes);
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        let _ = (offset, bytes);
        Err(Error::new(Errno::EOPNOTSUPP))
    }
}
