// SPDX-License-Identifier: MPL-2.0

use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use aster_fuse::{
    EntryReply, FUSE_ROOT_ID, FuseFileHandle, FuseInitFlags, FuseNodeId, ReadReq,
    ops::read_index::ReaddirplusOperation,
};
use aster_virtio::device::filesystem::device::AttrVersion;

use super::{
    fs::VirtioFs,
    inode::{VirtioFsInode, metadata_from_attr},
    wal_file::{LOCAL_INO, WalFile},
    wal_namespace::{
        CHUNK_BYTES, Error as NamespaceError, MAX_FILE_BYTES, Namespace, Operation, Outcome,
        wire::{WireError, Writer},
    },
};
use crate::{
    fs::{
        file::{AccessMode, InodeMode, InodeType, StatusFlags},
        utils::DirentVisitor,
        vfs::inode::{FileOps, Inode, Metadata},
    },
    prelude::*,
    process::posix_thread::AsPosixThread,
    time::clocks::RealTimeCoarseClock,
    vm::page_cache::{Vmo, VmoOptions},
};

const ROOT: u64 = 1;
const MAX_ENTRIES: usize = 4096;
const CAPACITY: usize = 1024 * 1024;
const IMPORT_BYTES: u32 = 64 * 1024;
pub(super) const TAG: &str = "pvisor-wal-stage";

pub(super) fn ids() -> Option<(u64, u64)> {
    #[cfg(target_arch = "x86_64")]
    return crate::device::wal_stage_ids();
    #[cfg(not(target_arch = "x86_64"))]
    None
}

pub(super) struct WalStage {
    writer: Writer,
    objects: BTreeMap<u64, Arc<dyn Inode>>,
    local_data: BTreeMap<u64, Vec<u8>>,
    local_capacity: usize,
    baseline_objects: BTreeMap<u64, u64>,
    clean: BTreeMap<u64, CleanPages>,
    directories: BTreeMap<u64, Directory>,
    metadata: BTreeMap<u64, Metadata>,
}

struct Directory {
    id: u64,
    parent_ino: u64,
}

struct CleanPages {
    /// Baseline bytes beyond a published truncation can never reappear.
    end: usize,
    loaded: BTreeSet<usize>,
}

impl WalStage {
    pub(super) fn load(
        fs: &Arc<VirtioFs>,
        root: &Arc<VirtioFsInode>,
        ids: (u64, u64),
    ) -> Result<Self> {
        let mut entries = Vec::new();
        let mut objects: BTreeMap<u64, Arc<dyn Inode>> = BTreeMap::new();
        let mut baseline_objects = BTreeMap::new();
        let mut metadata = BTreeMap::from([(root.ino(), root.cached_metadata())]);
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
            for (name, inode, attrs) in children {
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
            ids.0,
            ids.1,
            directories.values().map(|dir| dir.id).collect(),
            entries,
            CAPACITY,
        )
        .map_err(|_| Error::new(Errno::EINVAL))?;
        namespace.admit_baseline_writes(baseline_objects.values().copied());
        Ok(Self {
            writer: Writer::new(namespace, CAPACITY),
            objects,
            local_data: BTreeMap::new(),
            local_capacity: 0,
            baseline_objects,
            clean: BTreeMap::new(),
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

    pub(super) fn copied_object(&self, ino: u64) -> Option<u64> {
        let object = *self.baseline_objects.get(&ino)?;
        self.local_data.contains_key(&object).then_some(object)
    }

    fn baseline_object(&self, ino: u64) -> Result<u64> {
        self.baseline_objects
            .get(&ino)
            .copied()
            .ok_or_else(|| Error::new(Errno::EROFS))
    }

    fn begin_copy_up(&mut self, inode: &VirtioFsInode, object: u64) -> Result<()> {
        if self.local_data.contains_key(&object) {
            return Ok(());
        }
        let size = self.metadata(inode.ino())?.size;
        if size > CAPACITY.saturating_sub(self.local_capacity) {
            return_errno!(Errno::ENOSPC);
        }
        let mut data = Vec::new();
        data.try_reserve_exact(size)
            .map_err(|_| Error::new(Errno::ENOMEM))?;
        data.resize(size, 0);
        self.local_capacity += data.capacity();
        self.local_data.insert(object, data);
        self.clean.insert(
            object,
            CleanPages {
                end: size,
                loaded: BTreeSet::new(),
            },
        );
        Ok(())
    }

    fn load_clean_pages(
        &mut self,
        inode: &VirtioFsInode,
        handle: FuseFileHandle,
        object: u64,
        start: usize,
        end: usize,
    ) -> Result<()> {
        let Some(clean) = self.clean.get_mut(&object) else {
            return Ok(());
        };
        let end = end.min(clean.end);
        if start >= end {
            return Ok(());
        }
        let data = self.local_data.get_mut(&object).unwrap();
        let mut page = start / PAGE_SIZE;
        let last = end.div_ceil(PAGE_SIZE);
        while page < last {
            if clean.loaded.contains(&page) {
                page += 1;
                continue;
            }
            let mut next = page + 1;
            while next < last
                && next - page < CHUNK_BYTES / PAGE_SIZE
                && !clean.loaded.contains(&next)
            {
                next += 1;
            }
            let mut offset = page * PAGE_SIZE;
            let limit = (next * PAGE_SIZE).min(clean.end);
            while offset < limit {
                let mut writer = VmWriter::from(&mut data[offset..limit]).to_fallible();
                let read = inode.direct_read_at(offset, &mut writer, handle, 0)?;
                if read == 0 {
                    return_errno!(Errno::EIO);
                }
                offset += read;
            }
            clean.loaded.extend(page..next);
            page = next;
        }
        Ok(())
    }

    pub(super) fn read_baseline(
        &mut self,
        inode: &VirtioFsInode,
        handle: FuseFileHandle,
        object: u64,
        offset: usize,
        writer: &mut VmWriter,
    ) -> Result<usize> {
        self.load_clean_pages(
            inode,
            handle,
            object,
            offset,
            offset.saturating_add(writer.avail()),
        )?;
        self.read(object, offset, writer)
    }

    pub(super) fn snapshot_baseline(
        &mut self,
        inode: &VirtioFsInode,
        handle: FuseFileHandle,
        object: u64,
    ) -> Result<Arc<Vmo>> {
        let size = self.metadata(inode.ino())?.size;
        self.load_clean_pages(inode, handle, object, 0, size)?;
        self.snapshot(object)
    }

    pub(super) fn snapshot(&self, object: u64) -> Result<Arc<Vmo>> {
        let data = &self.local_data[&object];
        let vmo = VmoOptions::new(data.len()).alloc()?;
        vmo.write(0, &mut VmReader::from(data.as_slice()).to_fallible())?;
        Ok(vmo)
    }

    pub(super) fn write_baseline(
        &mut self,
        inode: &VirtioFsInode,
        handle: FuseFileHandle,
        offset: usize,
        append: bool,
        reader: &mut VmReader,
    ) -> Result<usize> {
        if !reader.has_remain() {
            return Ok(0);
        }
        let object = self.baseline_object(inode.ino())?;
        self.begin_copy_up(inode, object)?;
        self.write_data(object, offset, append, reader, Some((inode, handle)))
    }

    pub(super) fn resize_baseline(&mut self, inode: &VirtioFsInode, size: usize) -> Result<()> {
        let object = self.baseline_object(inode.ino())?;
        if size as u64 > MAX_FILE_BYTES {
            return_errno!(Errno::EFBIG);
        }
        if self.metadata(inode.ino())?.size == size {
            return Ok(());
        }
        if self.local_data.contains_key(&object) {
            return self.resize(object, size);
        }
        if size == 0 {
            self.commit(Operation::Resize { object, size: 0 })?;
            self.local_data.insert(object, Vec::new());
            self.update_size(object, 0);
            return Ok(());
        }
        self.begin_copy_up(inode, object)?;
        self.resize(object, size)
    }

    pub(super) fn create(
        &mut self,
        fs: &Arc<VirtioFs>,
        parent: u64,
        name: &str,
        mode: InodeMode,
    ) -> Result<Arc<dyn Inode>> {
        let mode = InodeMode::from_bits_truncate(mode.bits() & 0o777);
        let directory = self.directory(parent)?.id;
        let thread = current_thread!();
        let credentials = thread
            .as_posix_thread()
            .ok_or_else(|| Error::new(Errno::EPERM))?
            .credentials();
        let owner = credentials.fsuid();
        let parent = self.metadata(parent)?;
        let group = if parent.mode.contains(InodeMode::S_ISGID) {
            parent.gid
        } else {
            credentials.fsgid()
        };
        let Outcome::Created(object) = self.commit(Operation::Create {
            directory,
            name: name.as_bytes().to_vec(),
            mode: mode.bits(),
        })?
        else {
            unreachable!();
        };
        let file = Arc::new(WalFile::new(fs, object));
        let mut attrs = Metadata::new_file(file.ino(), mode, PAGE_SIZE, fs.container_device_id());
        attrs.uid = owner;
        attrs.gid = group;
        self.metadata.insert(file.ino(), attrs);
        self.local_data.insert(object, Vec::new());
        self.objects.insert(object, file.clone());
        Ok(file)
    }

    pub(super) fn read(&self, object: u64, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        let data = &self.local_data[&object];
        let available = data.get(offset..).unwrap_or_default();
        let length = available.len().min(writer.avail());
        match writer.write_fallible(&mut VmReader::from(&available[..length]).to_fallible()) {
            Ok(copied) | Err((_, copied @ 1..)) => Ok(copied),
            Err((error, 0)) => Err(error.into()),
        }
    }

    pub(super) fn write(
        &mut self,
        object: u64,
        offset: usize,
        append: bool,
        reader: &mut VmReader,
    ) -> Result<usize> {
        self.write_data(object, offset, append, reader, None)
    }

    fn write_data(
        &mut self,
        object: u64,
        offset: usize,
        append: bool,
        reader: &mut VmReader,
        backing: Option<(&VirtioFsInode, FuseFileHandle)>,
    ) -> Result<usize> {
        if !reader.has_remain() {
            return Ok(0);
        }
        let old_len = self.local_data[&object].len();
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
        if let Some((inode, handle)) = backing {
            // Only boundary pages can contain bytes the write does not replace.
            if offset % PAGE_SIZE != 0 {
                self.load_clean_pages(
                    inode,
                    handle,
                    object,
                    offset,
                    end.min(offset.div_ceil(PAGE_SIZE) * PAGE_SIZE),
                )?;
            }
            if end % PAGE_SIZE != 0 {
                self.load_clean_pages(inode, handle, object, (end / PAGE_SIZE) * PAGE_SIZE, end)?;
            }
        }
        self.reserve_data(object, end)?;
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
        let target = self.local_data.get_mut(&object).unwrap();
        target.resize(old_len.max(end), 0);
        target[offset..end].copy_from_slice(data);
        if let Some(clean) = self.clean.get_mut(&object) {
            clean
                .loaded
                .extend(offset.div_ceil(PAGE_SIZE)..end / PAGE_SIZE);
        }
        self.update_size(object, old_len.max(end));
        Ok(copied)
    }

    pub(super) fn resize(&mut self, object: u64, size: usize) -> Result<()> {
        if size as u64 > MAX_FILE_BYTES {
            return_errno!(Errno::EFBIG);
        }
        let old_len = self.local_data[&object].len();
        if old_len == size {
            return Ok(());
        }
        self.reserve_data(object, size)?;
        self.commit(Operation::Resize {
            object,
            size: size as u64,
        })?;
        self.local_data.get_mut(&object).unwrap().resize(size, 0);
        if let Some(clean) = self.clean.get_mut(&object) {
            clean.end = clean.end.min(size);
        }
        self.update_size(object, size);
        Ok(())
    }

    fn reserve_data(&mut self, object: u64, end: usize) -> Result<()> {
        let data = self.local_data.get_mut(&object).unwrap();
        let old_capacity = data.capacity();
        if end <= old_capacity {
            return Ok(());
        }
        if end - old_capacity > CAPACITY.saturating_sub(self.local_capacity) {
            return_errno!(Errno::ENOSPC);
        }
        data.try_reserve_exact(end - data.len())
            .map_err(|_| Error::new(Errno::ENOMEM))?;
        self.local_capacity += data.capacity() - old_capacity;
        Ok(())
    }

    fn update_size(&mut self, object: u64, size: usize) {
        let now = RealTimeCoarseClock::get().read_time();
        let attrs = self.metadata.get_mut(&self.objects[&object].ino()).unwrap();
        attrs.size = size;
        attrs.nr_sectors_allocated = size.div_ceil(512);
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

    pub(super) fn unlink(&mut self, parent: u64, name: &str) -> Result<()> {
        if self.lookup(parent, name)?.type_() != InodeType::File {
            return_errno!(Errno::EISDIR);
        }
        self.commit(Operation::Unlink {
            directory: self.directory(parent)?.id,
            name: name.as_bytes().to_vec(),
        })
        .map(|_| ())
    }

    pub(super) fn rename(
        &mut self,
        from_parent: u64,
        from: &str,
        to_parent: u64,
        to: &str,
        replace: bool,
    ) -> Result<()> {
        if self.lookup(from_parent, from)?.type_() != InodeType::File {
            return_errno!(Errno::EOPNOTSUPP);
        }
        match self.lookup(to_parent, to) {
            Ok(inode) if inode.type_() != InodeType::File => return_errno!(Errno::EISDIR),
            Err(error) if error.error() != Errno::ENOENT => return Err(error),
            _ => {}
        }
        self.commit(Operation::Rename {
            from_directory: self.directory(from_parent)?.id,
            from: from.as_bytes().to_vec(),
            to_directory: self.directory(to_parent)?.id,
            to: to.as_bytes().to_vec(),
            replace,
        })
        .map(|_| ())
    }

    fn commit(&mut self, op: Operation) -> Result<Outcome> {
        let outcome = self
            .writer
            .commit_with(op, publish)
            .map_err(|err| match err {
                StageError::Kernel(error) => error,
                StageError::Wire(WireError::Capacity | WireError::State(NamespaceError::Full)) => {
                    Error::new(Errno::ENOSPC)
                }
                StageError::Wire(WireError::State(NamespaceError::Missing)) => {
                    Error::new(Errno::ENOENT)
                }
                StageError::Wire(WireError::State(NamespaceError::Exists)) => {
                    Error::new(Errno::EEXIST)
                }
                StageError::Wire(_) => Error::new(Errno::EINVAL),
            })?;
        if let Outcome::Unlinked(object)
        | Outcome::Renamed {
            replaced: Some(object),
            ..
        } = outcome
        {
            self.metadata
                .get_mut(&self.objects[&object].ino())
                .unwrap()
                .nr_hard_links = 0;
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

fn publish(offset: usize, frame: &[u8]) -> core::result::Result<(), StageError> {
    #[cfg(target_arch = "x86_64")]
    let result = crate::device::publish_wal_frame(offset, frame);
    #[cfg(not(target_arch = "x86_64"))]
    let result = {
        let _ = (offset, frame);
        Err(Error::new(Errno::EOPNOTSUPP))
    };
    result.map_err(StageError::Kernel)
}
