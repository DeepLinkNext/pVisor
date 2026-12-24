// SPDX-License-Identifier: MPL-2.0

use core::{
    fmt::Display,
    sync::atomic::{AtomicU8, Ordering},
};

use aster_util::{ranged_integer::RangedU32, slot_vec::SlotVec};
use ostd::sync::RwArc;

use super::file_handle::FileLike;
use crate::{
    fs::vfs::range_lock::RangeLockOwner, prelude::*, process::posix_thread::FileTableRefMut,
};

/// Represents a validated, non-negative file descriptor.
///
/// The value is guaranteed to be in the range `[0, i32::MAX]`.
/// Use [`RawFileDesc`] at syscall boundaries,
/// then convert to `FileDesc` via `TryFrom` for kernel-internal use.
///
/// Some system calls (e.g., `fcntl`) reinterpret
/// values of types other than [`RawFileDesc`] (e.g., `u64` or `usize`)
/// as file descriptors. Linux typically truncates the high bits
/// without checking whether the full argument fits in range.
/// To avoid accidental misuse, we do not implement `TryFrom` for
/// those types. The syscall layer should first convert them to
/// a [`RawFileDesc`] in an explicit, syscall-specific way,
/// and then convert that value to a `FileDesc`.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct FileDesc(RangedU32<0, { i32::MAX as _ }>);

/// A raw file descriptor as received from or returned to user space.
///
/// This is the `int` type from Linux syscall signatures.
/// It may hold negative sentinel values like `AT_FDCWD` (-100).
/// Convert to [`FileDesc`] via `TryFrom` before use.
pub(crate) type RawFileDesc = i32;

impl FileDesc {
    /// File descriptor 0.
    pub(crate) const ZERO: Self = Self(RangedU32::new(0));
}

impl Display for FileDesc {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}", self.0.get())
    }
}

impl From<FileDesc> for RawFileDesc {
    fn from(value: FileDesc) -> Self {
        value.0.get() as _
    }
}

impl From<FileDesc> for isize {
    fn from(value: FileDesc) -> Self {
        value.0.get() as _
    }
}

impl From<FileDesc> for u32 {
    fn from(value: FileDesc) -> Self {
        value.0.get()
    }
}

impl From<FileDesc> for u64 {
    fn from(value: FileDesc) -> Self {
        value.0.get() as _
    }
}

impl From<FileDesc> for usize {
    fn from(value: FileDesc) -> Self {
        value.0.get() as _
    }
}

// Intentionally, `TryFrom<RawFileDesc>` is
// the only `TryFrom` implementation for `FileDesc`.
//
// We do not implement conversions from wider integer types
// for Linux compatibility reasons; see the `FileDesc` type docs.
// We also do not implement `TryFrom<u32>` directly,
// to encourage callers to name `RawFileDesc` explicitly
// instead of using a plain `u32`.
impl TryFrom<RawFileDesc> for FileDesc {
    type Error = Error;

    fn try_from(value: RawFileDesc) -> Result<Self> {
        if value < 0 {
            return_errno_with_message!(Errno::EBADF, "negative FDs are not valid");
        }
        Ok(Self(RangedU32::new(value.cast_unsigned())))
    }
}

/// A file table.
///
/// A file table is created within an [`RwArc`] and remains within it (see [`Self::new`] and
/// [`Self::fork_from`]). The file table's address is used as a [`RangeLockOwner`], so users should
/// not try to move the file table to a different address.
pub(crate) struct FileTable {
    table: SlotVec<FileSlot>,
}

enum FileSlot {
    Reserved,
    Installed(FileTableEntry),
}

impl Context<'_> {
    /// Publishes a ready file using the caller's limit, even for a shared table.
    pub(crate) fn install_fd(&self, file: Arc<dyn FileLike>, flags: FdFlags) -> Result<FileDesc> {
        self.thread_local
            .borrow_file_table()
            .unwrap()
            .write()
            .insert(file, flags, self.process.nofile_limit())
    }
}

impl FileSlot {
    fn entry(&self) -> Option<&FileTableEntry> {
        match self {
            Self::Reserved => None,
            Self::Installed(entry) => Some(entry),
        }
    }
}

impl FileTable {
    /// Creates a new file table.
    pub(crate) fn new() -> RwArc<Self> {
        RwArc::new(Self {
            table: SlotVec::new(),
        })
    }

    /// Creates a new file table containing the installed descriptors in `parent`.
    pub(crate) fn fork_from(parent: &Self) -> RwArc<Self> {
        let mut table = SlotVec::with_capacity(parent.len());
        for (index, slot) in parent.table.idxes_and_items() {
            if let Some(entry) = slot.entry() {
                table.put_at(index, FileSlot::Installed(entry.clone()));
            }
        }
        RwArc::new(Self { table })
    }

    /// Returns the range-lock owner of `file_table`.
    pub(crate) fn range_lock_owner(file_table: &RwArc<Self>) -> RangeLockOwner {
        RangeLockOwner::from_address(file_table.as_ptr().addr())
    }

    fn as_range_lock_owner(&self) -> RangeLockOwner {
        RangeLockOwner::from_address(self as *const Self as usize)
    }

    pub(crate) fn len(&self) -> usize {
        self.table.slots_len()
    }

    /// Duplicates `fd` onto the lowest-numbered available descriptor equal to
    /// or greater than `ceil_fd`.
    pub(crate) fn dup_ceil(
        &mut self,
        fd: FileDesc,
        ceil_fd: FileDesc,
        flags: FdFlags,
        limit: usize,
    ) -> Result<FileDesc> {
        let entry = self.duplicate_entry(fd, flags)?;
        self.allocate(ceil_fd, limit, FileSlot::Installed(entry))
    }

    /// Duplicates `fd` onto the exact descriptor number `new_fd`.
    pub(crate) fn dup_exact(
        &mut self,
        fd: FileDesc,
        new_fd: FileDesc,
        flags: FdFlags,
    ) -> Result<Option<ClosedFile>> {
        let entry = self.duplicate_entry(fd, flags)?;
        if matches!(self.table.get(new_fd.into()), Some(FileSlot::Reserved)) {
            return_errno_with_message!(Errno::EBUSY, "destination FD is reserved");
        }
        // Replacing the highest descriptor must not shrink and regrow the table.
        let previous = self.table.put_at(new_fd.into(), FileSlot::Installed(entry));
        Ok(previous.map(|slot| {
            let FileSlot::Installed(entry) = slot else {
                unreachable!()
            };
            ClosedFile::new(entry.file, self.as_range_lock_owner())
        }))
    }

    fn duplicate_entry(&self, fd: FileDesc, flags: FdFlags) -> Result<FileTableEntry> {
        Ok(FileTableEntry::new(self.get_file(fd)?.clone(), flags))
    }

    pub(crate) fn insert(
        &mut self,
        item: Arc<dyn FileLike>,
        flags: FdFlags,
        limit: usize,
    ) -> Result<FileDesc> {
        let entry = FileTableEntry::new(item, flags);
        self.allocate(FileDesc::ZERO, limit, FileSlot::Installed(entry))
    }

    fn allocate(&mut self, start: FileDesc, limit: usize, slot: FileSlot) -> Result<FileDesc> {
        let index = self
            .table
            .put_in(usize::from(start)..limit, slot)
            .ok_or(Errno::EMFILE)?;
        Ok((index as RawFileDesc).try_into().unwrap())
    }

    fn remove_slot(&mut self, fd: FileDesc) -> Option<FileSlot> {
        let slot = self.table.remove(fd.into())?;
        if usize::from(fd) + 1 == self.table.slots_len() {
            self.table.trim_tail();
        }
        Some(slot)
    }

    pub(crate) fn close_file(&mut self, fd: FileDesc) -> Option<ClosedFile> {
        self.table.get(fd.into())?.entry()?;
        let Some(FileSlot::Installed(removed_entry)) = self.remove_slot(fd) else {
            unreachable!();
        };
        // POSIX record locks are process-associated and Linux drops them when any fd for the inode is
        // closed by that process, even if duplicated descriptors still exist.
        //
        // Reference: <https://man7.org/linux/man-pages/man2/fcntl_locking.2.html>
        Some(ClosedFile::new(
            removed_entry.file,
            self.as_range_lock_owner(),
        ))
    }

    pub(crate) fn close_files_on_exec(&mut self) -> Vec<ClosedFile> {
        self.close_files(|entry| entry.flags().contains(FdFlags::CLOEXEC))
    }

    fn close_files<F>(&mut self, should_close: F) -> Vec<ClosedFile>
    where
        F: Fn(&FileTableEntry) -> bool,
    {
        let mut closed_files = Vec::new();
        let closed_fds: Vec<FileDesc> = self
            .table
            .idxes_and_items()
            .filter_map(|(idx, slot)| {
                let entry = slot.entry()?;
                if should_close(entry) {
                    // Resource limits guarantee the table never exceeds `i32::MAX` entries.
                    Some((idx as RawFileDesc).try_into().unwrap())
                } else {
                    None
                }
            })
            .collect();

        for fd in closed_fds {
            closed_files.push(self.close_file(fd).unwrap());
        }

        closed_files
    }

    pub(crate) fn get_file(&self, fd: FileDesc) -> Result<&Arc<dyn FileLike>> {
        Ok(self.get_entry(fd)?.file())
    }

    pub(crate) fn get_entry(&self, fd: FileDesc) -> Result<&FileTableEntry> {
        self.table
            .get(fd.into())
            .and_then(FileSlot::entry)
            .ok_or_else(|| Error::with_message(Errno::EBADF, "the FD does not exist"))
    }

    pub(crate) fn get_entry_mut(&mut self, fd: FileDesc) -> Result<&mut FileTableEntry> {
        match self.table.get_mut(fd.into()) {
            Some(FileSlot::Installed(entry)) => Ok(entry),
            _ => return_errno_with_message!(Errno::EBADF, "the FD does not exist"),
        }
    }

    pub(crate) fn fds_and_files(&self) -> impl Iterator<Item = (FileDesc, &'_ Arc<dyn FileLike>)> {
        // Resource limits guarantee the table never exceeds `i32::MAX` entries.
        self.table.idxes_and_items().filter_map(|(idx, slot)| {
            let entry = slot.entry()?;
            Some(((idx as RawFileDesc).try_into().unwrap(), entry.file()))
        })
    }
}

impl Drop for FileTable {
    fn drop(&mut self) {
        for (_, file) in self.fds_and_files() {
            if let Ok(inode_handle) = file.as_inode_handle_or_err() {
                inode_handle.release_range_locks(self.as_range_lock_owner());
            }
        }
    }
}

/// Owns descriptor numbers without installing any files in the shared table.
///
/// Only this receipt can install the files. Dropping it returns the numbers
/// without closing any file, so it can span a faultable user-memory copy.
#[must_use]
pub(crate) struct ReservedFds<T: AsRef<[FileDesc]>> {
    table: RwArc<FileTable>,
    fds: Option<T>,
}

pub(crate) type FdReservation<const N: usize> = ReservedFds<[FileDesc; N]>;
pub(crate) type FdPrefix = ReservedFds<Vec<FileDesc>>;

impl<const N: usize> FdReservation<N> {
    pub(crate) fn for_context(ctx: &Context) -> Result<Self> {
        Self::new(
            ctx.thread_local.borrow_file_table().unwrap(),
            ctx.process.nofile_limit(),
        )
    }

    pub(crate) fn new(table: &RwArc<FileTable>, limit: usize) -> Result<Self> {
        let mut fds = [FileDesc::ZERO; N];
        let mut locked = table.write();
        for i in 0..N {
            match locked.allocate(FileDesc::ZERO, limit, FileSlot::Reserved) {
                Ok(fd) => fds[i] = fd,
                Err(err) => {
                    for &fd in &fds[..i] {
                        locked.remove_slot(fd);
                    }
                    return Err(err);
                }
            }
        }
        drop(locked);
        Ok(Self {
            table: table.clone(),
            fds: Some(fds),
        })
    }

    pub(crate) fn fds(&self) -> [FileDesc; N] {
        self.fds.unwrap()
    }

    pub(crate) fn install(self, entries: [FileTableEntry; N]) {
        self.install_entries(entries.into_iter());
    }
}

impl FdPrefix {
    /// SCM_RIGHTS delivers as many descriptors as the receiver can accept.
    pub(crate) fn reserve(table: &RwArc<FileTable>, limit: usize, capacity: usize) -> Self {
        let mut fds = Vec::with_capacity(capacity);
        let mut locked = table.write();
        for _ in 0..capacity {
            let Ok(fd) = locked.allocate(FileDesc::ZERO, limit, FileSlot::Reserved) else {
                break;
            };
            fds.push(fd);
        }
        drop(locked);
        Self {
            table: table.clone(),
            fds: Some(fds),
        }
    }

    pub(crate) fn fds(&self) -> &[FileDesc] {
        self.fds.as_deref().unwrap()
    }

    pub(crate) fn install(self, files: &[Arc<dyn FileLike>], flags: FdFlags) {
        let files = &files[..self.fds().len()];
        self.install_entries(
            files
                .iter()
                .map(|file| FileTableEntry::new(file.clone(), flags)),
        );
    }
}

impl<T: AsRef<[FileDesc]>> ReservedFds<T> {
    fn install_entries(mut self, entries: impl ExactSizeIterator<Item = FileTableEntry>) {
        let fds = self.fds.take().unwrap();
        assert_eq!(fds.as_ref().len(), entries.len());
        let mut table = self.table.write();
        for (&fd, entry) in fds.as_ref().iter().zip(entries) {
            let slot = table.table.get_mut(fd.into()).unwrap();
            assert!(matches!(slot, FileSlot::Reserved));
            *slot = FileSlot::Installed(entry);
        }
    }
}

impl<T: AsRef<[FileDesc]>> Drop for ReservedFds<T> {
    fn drop(&mut self) {
        if let Some(fds) = self.fds.take() {
            let mut table = self.table.write();
            for &fd in fds.as_ref() {
                assert!(matches!(
                    table.table.get(fd.into()),
                    Some(FileSlot::Reserved)
                ));
                table.remove_slot(fd);
            }
        }
    }
}

/// A file removed from a [`FileTable`] whose close cleanup is pending.
///
/// Dropping this value may block, so it must be dropped after releasing the file-table lock.
#[must_use = "close cleanup runs when this value is dropped"]
pub(crate) struct ClosedFile {
    file: Arc<dyn FileLike>,
    range_lock_owner: RangeLockOwner,
}

impl ClosedFile {
    fn new(file: Arc<dyn FileLike>, range_lock_owner: RangeLockOwner) -> Self {
        Self {
            file,
            range_lock_owner,
        }
    }
}

impl Drop for ClosedFile {
    fn drop(&mut self) {
        if let Ok(inode_handle) = self.file.as_inode_handle_or_err() {
            inode_handle.release_range_locks(self.range_lock_owner);
        }
    }
}

/// A helper trait that provides methods to operate the file table.
pub(crate) trait WithFileTable {
    /// Calls `f` with the file table.
    ///
    /// This method is lockless if the file table is not shared. Otherwise, `f` is called while
    /// holding the read lock on the file table.
    fn read_with<R>(&mut self, f: impl FnOnce(&FileTable) -> R) -> R;
}

impl WithFileTable for FileTableRefMut<'_> {
    fn read_with<R>(&mut self, f: impl FnOnce(&FileTable) -> R) -> R {
        let file_table = self.unwrap();

        if let Some(inner) = file_table.get() {
            f(inner)
        } else {
            f(&file_table.read())
        }
    }
}

/// Gets a file from a file descriptor as fast as possible.
///
/// `file_table` should be a mutable borrow of the file table contained in the `file_table` field
/// (which is a [`RefCell`]) in [`ThreadLocal`]. A mutable borrow is required because its
/// exclusivity can be useful for achieving lockless file lookups.
///
/// If the file table is not shared with another thread, this macro will be free of locks
/// ([`RwArc::read`]) and free of reference counting ([`Arc::clone`]).
///
/// If the file table is shared, the read lock is taken, the file is cloned, and then the read lock
/// is released. Cloning and releasing the lock is necessary because we cannot hold such locks when
/// operating on files, since many operations on files can block.
///
/// Note: This has to be a macro due to a limitation in the Rust borrow check implementation. Once
/// <https://github.com/rust-lang/rust/issues/58910> is fixed, we can try to convert this macro to
/// a function.
///
/// [`RefCell`]: core::cell::RefCell
/// [`ThreadLocal`]: crate::process::posix_thread::ThreadLocal
/// [`RwArc::read`]: ostd::sync::RwArc::read
macro_rules! get_file_fast {
    ($file_table:expr, $file_desc:expr) => {{
        use alloc::borrow::Cow;

        use ostd::sync::RwArc;
        use $crate::{
            fs::file::file_table::{FileDesc, FileTable},
            process::posix_thread::FileTableRefMut,
        };

        let file_table: &mut FileTableRefMut<'_> = $file_table;
        let file_table: &mut RwArc<FileTable> = file_table.unwrap();
        let file_desc: FileDesc = $file_desc;

        if let Some(inner) = file_table.get() {
            // Fast path: The file table is not shared, we can get the file in a lockless way.
            Cow::Borrowed(inner.get_file(file_desc)?)
        } else {
            // Slow path: The file table is shared, we need to hold the lock and clone the file.
            Cow::Owned(file_table.read().get_file(file_desc)?.clone())
        }
    }};
}

pub(crate) use get_file_fast;

pub(crate) struct FileTableEntry {
    file: Arc<dyn FileLike>,
    flags: AtomicU8,
}

impl FileTableEntry {
    pub(crate) fn new(file: Arc<dyn FileLike>, flags: FdFlags) -> Self {
        Self {
            file,
            flags: AtomicU8::new(flags.bits()),
        }
    }

    pub(crate) fn file(&self) -> &Arc<dyn FileLike> {
        &self.file
    }

    pub(crate) fn flags(&self) -> FdFlags {
        FdFlags::from_bits(self.flags.load(Ordering::Relaxed)).unwrap()
    }

    pub(crate) fn set_flags(&self, flags: FdFlags) {
        self.flags.store(flags.bits(), Ordering::Relaxed);
    }
}

impl Clone for FileTableEntry {
    fn clone(&self) -> Self {
        Self {
            file: self.file.clone(),
            flags: AtomicU8::new(self.flags.load(Ordering::Relaxed)),
        }
    }
}

bitflags! {
    pub(crate) struct FdFlags: u8 {
        /// Close on exec
        const CLOEXEC = 1;
    }
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;

    use super::*;
    use crate::events::{EventFile, EventFileFlags};

    #[ktest]
    fn reserved_descriptors_are_not_files_until_installed() {
        let table = FileTable::new();
        let file: Arc<dyn FileLike> = Arc::new(EventFile::new(0, EventFileFlags::empty()));
        let flags = FdFlags::CLOEXEC;
        let source = table
            .write()
            .insert(file.clone(), FdFlags::empty(), 256)
            .unwrap();
        assert!(matches!(
            FdReservation::<2>::new(&table, 2),
            Err(e) if e.error() == Errno::EMFILE
        ));
        assert_eq!(table.read().len(), 1);
        let reservation = FdReservation::new(&table, 256).unwrap();
        let [first, second] = reservation.fds();

        let fork = FileTable::fork_from(&table.read());
        assert!(fork.read().get_file(first).is_err());
        assert_eq!(
            fork.write().insert(file.clone(), flags, 256).unwrap(),
            first
        );
        {
            let mut locked = table.write();
            assert_eq!(locked.fds_and_files().count(), 1);
            assert!(matches!(locked.get_file(first), Err(e) if e.error() == Errno::EBADF));
            assert!(locked.close_file(first).is_none());
            assert!(matches!(
                locked.dup_exact(source, second, flags),
                Err(e) if e.error() == Errno::EBUSY
            ));
            assert!(locked.dup_ceil(source, first, flags, 256).unwrap() > second);
        }

        drop(reservation);
        let reservation = FdReservation::new(&table, 256).unwrap();
        assert_eq!(reservation.fds(), [first, second]);
        reservation.install(core::array::from_fn(|_| {
            FileTableEntry::new(file.clone(), flags)
        }));
        for fd in [first, second] {
            assert!(Arc::ptr_eq(table.read().get_file(fd).unwrap(), &file));
            assert_eq!(table.read().get_entry(fd).unwrap().flags(), flags);
        }
    }
}
