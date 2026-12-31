// SPDX-License-Identifier: MPL-2.0

use aster_util::printer::VmPrinter;

use crate::{
    fs::{
        file::{InodeType, mkmod},
        procfs::{
            ProcDir, StaticEntry,
            template::{
                ProcDirOps, ProcFile, ProcFileOps, ReaddirEntry, listed_entries_from_table,
                lookup_child_from_table, visit_listed_entries,
            },
        },
        vfs::inode::Inode,
    },
    prelude::*,
};

const MAX_USER_WATCHES: usize = 1_048_576;
const MAX_USER_INSTANCES: usize = 8_192;
const MAX_QUEUED_EVENTS: usize = 16_384;

/// Represents the inode at `/proc/sys/fs/inotify`.
pub(super) struct InotifyDirOps;

impl InotifyDirOps {
    pub(super) fn new_inode(parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        // Reference: <https://elixir.bootlin.com/linux/v6.16.5/source/fs/notify/inotify/inotify_user.c#L1027>
        ProcDir::new(Self, parent, mkmod!(a+rx))
    }

    const STATIC_ENTRIES: &'static [StaticEntry] = &[
        (
            "max_queued_events",
            InodeType::File,
            |parent| InotifyLimitFileOps::<MAX_QUEUED_EVENTS>::new_inode(parent),
        ),
        (
            "max_user_instances",
            InodeType::File,
            |parent| InotifyLimitFileOps::<MAX_USER_INSTANCES>::new_inode(parent),
        ),
        (
            "max_user_watches",
            InodeType::File,
            |parent| InotifyLimitFileOps::<MAX_USER_WATCHES>::new_inode(parent),
        ),
    ];
}

impl ProcDirOps for InotifyDirOps {
    fn lookup_child(&self, this_dir: &ProcDir<Self>, name: &str) -> Result<Arc<dyn Inode>> {
        if let Some(child) = lookup_child_from_table(name, Self::STATIC_ENTRIES, |f| {
            (f)(this_dir.this_weak().clone())
        }) {
            return Ok(child);
        }
        return_errno_with_message!(Errno::ENOENT, "the file does not exist");
    }

    fn visit_entries_from_offset<'a, F>(&'a self, offset: usize, visit_fn: F) -> Result<()>
    where
        F: FnMut(ReaddirEntry<'a>) -> Result<()>,
    {
        visit_listed_entries(
            offset,
            listed_entries_from_table(Self::STATIC_ENTRIES),
            visit_fn,
        )
    }
}

struct InotifyLimitFileOps<const VALUE: usize>;

impl<const VALUE: usize> InotifyLimitFileOps<VALUE> {
    fn new_inode(parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        ProcFile::new(Self, parent, mkmod!(a+r))
    }
}

impl<const VALUE: usize> ProcFileOps for InotifyLimitFileOps<VALUE> {
    fn read_at(&self, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        let mut printer = VmPrinter::new_skip(writer, offset);
        writeln!(printer, "{VALUE}")?;
        Ok(printer.bytes_written())
    }

    fn write_at(&self, _offset: usize, _reader: &mut VmReader) -> Result<usize> {
        return_errno_with_message!(
            Errno::EOPNOTSUPP,
            "writing to `/proc/sys/fs/inotify` is not supported"
        );
    }
}
