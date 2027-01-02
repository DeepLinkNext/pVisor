// SPDX-License-Identifier: MPL-2.0

use core::sync::atomic::Ordering;

use aster_util::printer::VmPrinter;

use crate::{
    fs::{
        file::{InodeType, mkmod},
        procfs::{
            StaticEntry,
            template::{
                ProcDir, ProcDirOps, ProcFile, ProcFileOps, ReaddirEntry,
                listed_entries_from_table, lookup_child_from_table, read_i32_from,
                visit_listed_entries,
            },
        },
        vfs::inode::Inode,
    },
    net::socket::{ip::UNPRIVILEGED_PORT_START, util::check_net_admin},
    prelude::*,
};

pub(super) struct NetDirOps(&'static [StaticEntry]);

impl NetDirOps {
    pub(super) fn new_inode(parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        const NET: &[StaticEntry] = &[("ipv4", InodeType::Dir, |parent| {
            ProcDir::new(NetDirOps(IPV4), parent, mkmod!(a + rx))
        })];
        const IPV4: &[StaticEntry] = &[("ip_unprivileged_port_start", InodeType::File, |parent| {
            ProcFile::new(PortStart, parent, mkmod!(a + r, u + w))
        })];
        ProcDir::new(Self(NET), parent, mkmod!(a + rx))
    }
}

impl ProcDirOps for NetDirOps {
    fn lookup_child(&self, dir: &ProcDir<Self>, name: &str) -> Result<Arc<dyn Inode>> {
        lookup_child_from_table(name, self.0, |f| f(dir.this_weak().clone()))
            .ok_or_else(|| Error::new(Errno::ENOENT))
    }

    fn visit_entries_from_offset<'a, F>(&'a self, offset: usize, visit_fn: F) -> Result<()>
    where
        F: FnMut(ReaddirEntry<'a>) -> Result<()>,
    {
        visit_listed_entries(offset, listed_entries_from_table(self.0), visit_fn)
    }
}

struct PortStart;

impl ProcFileOps for PortStart {
    fn read_at(&self, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        let mut printer = VmPrinter::new_skip(writer, offset);
        writeln!(
            printer,
            "{}",
            UNPRIVILEGED_PORT_START.load(Ordering::Relaxed)
        )?;
        Ok(printer.bytes_written())
    }

    fn write_at(&self, offset: usize, reader: &mut VmReader) -> Result<usize> {
        check_net_admin()?;
        let (value, len) = read_i32_from(reader)?;
        // The unprivileged ephemeral range begins at 32768.
        if offset != 0 || !(0..=32768).contains(&value) {
            return_errno!(Errno::EINVAL);
        }
        UNPRIVILEGED_PORT_START.store(value as u16, Ordering::Relaxed);
        Ok(len)
    }
}
