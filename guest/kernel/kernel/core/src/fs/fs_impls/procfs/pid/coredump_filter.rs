// SPDX-License-Identifier: MPL-2.0

use aster_util::printer::VmPrinter;

use super::{PidDirOps, TidDirOps};
use crate::{
    fs::{
        file::mkmod,
        procfs::template::{ProcFile, ProcFileOps},
        vfs::inode::Inode,
    },
    prelude::*,
    thread::Thread,
};

pub(super) struct CoreDumpFilter(TidDirOps);

impl CoreDumpFilter {
    pub(super) fn new_inode(dir: &PidDirOps, parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        ProcFile::new(
            Self(dir.tid_dir_ops().clone()),
            parent,
            mkmod!(a + r, u + w),
        )
    }
}

impl ProcFileOps for CoreDumpFilter {
    fn owner_thread(&self) -> Option<Arc<Thread>> {
        self.0.thread()
    }

    fn read_at(&self, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        let process = self.0.process().ok_or(Errno::ESRCH)?;
        let mask = {
            let guard = process.lock_vmar();
            let Some(vmar) = guard.as_ref() else {
                return Ok(0);
            };
            vmar.process_vm().coredump_filter()
        };
        let mut printer = VmPrinter::new_skip(writer, offset);
        writeln!(printer, "{mask:08x}")?;
        Ok(printer.bytes_written())
    }

    fn write_at(&self, _offset: usize, reader: &mut VmReader) -> Result<usize> {
        let (value, bytes) = reader.read_cstring_until_end(31)?;
        let text = value.to_str().map_err(|_| Errno::EINVAL)?;
        let text = text.strip_suffix('\n').unwrap_or(text);
        let text = text.strip_prefix('+').unwrap_or(text);
        let (digits, radix) =
            if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
                (hex, 16)
            } else if text.starts_with('0') {
                (text, 8)
            } else {
                (text, 10)
            };
        let mask = u32::from_str_radix(digits, radix).map_err(|_| Errno::EINVAL)?;
        let process = self.0.process().ok_or(Errno::ESRCH)?;
        let guard = process.lock_vmar();
        if let Some(vmar) = guard.as_ref() {
            vmar.process_vm().set_coredump_filter(mask);
        }
        Ok(bytes)
    }
}
