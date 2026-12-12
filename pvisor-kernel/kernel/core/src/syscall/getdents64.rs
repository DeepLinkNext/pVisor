// SPDX-License-Identifier: MPL-2.0

use core::marker::PhantomData;

use align_ext::AlignExt;

use super::SyscallReturn;
use crate::{
    fs,
    fs::{
        file::{
            InodeType,
            file_table::{RawFileDesc, get_file_fast},
        },
        utils::{DirentRef, DirentVisitor},
    },
    prelude::*,
};

pub(super) fn sys_getdents(
    raw_fd: RawFileDesc,
    buf_addr: Vaddr,
    buf_len: usize,
    ctx: &Context,
) -> Result<SyscallReturn> {
    debug!(
        "raw_fd = {}, buf_addr = 0x{:x}, buf_len = 0x{:x}",
        raw_fd, buf_addr, buf_len
    );

    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, raw_fd.try_into()?);
    let inode_handle = file.as_inode_handle_or_err()?;
    if inode_handle.path().type_() != InodeType::Dir {
        return_errno!(Errno::ENOTDIR);
    }
    let user_space = ctx.user_space();
    let writer = user_space.writer(buf_addr, buf_len)?;
    let mut reader = DirentBufferReader::<Dirent>::new(writer);
    let _ = inode_handle.readdir(&mut reader)?;
    let read_len = reader.read_len();
    fs::vfs::notify::on_access(&file);
    Ok(SyscallReturn::Return(read_len as _))
}

pub(super) fn sys_getdents64(
    raw_fd: RawFileDesc,
    buf_addr: Vaddr,
    buf_len: usize,
    ctx: &Context,
) -> Result<SyscallReturn> {
    debug!(
        "raw_fd = {}, buf_addr = 0x{:x}, buf_len = 0x{:x}",
        raw_fd, buf_addr, buf_len
    );

    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, raw_fd.try_into()?);
    let inode_handle = file.as_inode_handle_or_err()?;
    if inode_handle.path().type_() != InodeType::Dir {
        return_errno!(Errno::ENOTDIR);
    }
    let user_space = ctx.user_space();
    let writer = user_space.writer(buf_addr, buf_len)?;
    let mut reader = DirentBufferReader::<Dirent64>::new(writer);
    let _ = inode_handle.readdir(&mut reader)?;
    let read_len = reader.read_len();
    fs::vfs::notify::on_access(&file);
    Ok(SyscallReturn::Return(read_len as _))
}

trait DirentHeader: Pod {
    fn new(ino: u64, offset: u64, reclen: u16, type_: InodeType) -> Self;
}

struct DirentBufferReader<'a, T: DirentHeader> {
    writer: VmWriter<'a>,
    records: Vec<u8>,
    read_len: usize,
    phantom: PhantomData<T>,
}

impl<'a, T: DirentHeader> DirentBufferReader<'a, T> {
    pub(crate) fn new(writer: VmWriter<'a>) -> Self {
        Self {
            writer,
            records: Vec::new(),
            read_len: 0,
            phantom: PhantomData,
        }
    }

    fn append(&mut self, entry: &DirentRef<'_>) -> Result<()> {
        if entry.name.as_bytes().contains(&0) {
            return_errno_with_message!(Errno::E2BIG, "directory entry contains NUL");
        }
        let len = (size_of::<T>() + entry.name.len() + 1).align_up(8);
        let reclen = u16::try_from(len).map_err(|_| Error::new(Errno::EOVERFLOW))?;
        let end = self.records.len() + len;
        if end > self.writer.avail() {
            return_errno_with_message!(
                Errno::EINVAL,
                "the buffer is too small for the directory entry"
            );
        }
        let header = T::new(entry.ino, entry.offset as u64, reclen, entry.type_);
        self.records.extend_from_slice(header.as_bytes());
        self.records.extend_from_slice(entry.name.as_bytes());
        self.records.resize(end, 0);
        Ok(())
    }

    fn flush_slots(&mut self, boundaries: &[(usize, usize)], next_slot: &mut usize) -> Result<()> {
        let Some(&(_, resume_slot)) = boundaries.last() else {
            return Ok(());
        };
        match self
            .writer
            .write_fallible(&mut VmReader::from(self.records.as_slice()))
        {
            Ok(bytes) => {
                self.read_len += bytes;
                *next_slot = resume_slot;
                self.records.clear();
                Ok(())
            }
            Err((err, copied)) => {
                // Leave a partly copied record at the cursor for the next call.
                if let Some(&(bytes, slot)) =
                    boundaries.iter().rev().find(|&&(end, _)| end <= copied)
                {
                    self.read_len += bytes;
                    *next_slot = slot;
                }
                Err(err.into())
            }
        }
    }

    pub(crate) fn read_len(&self) -> usize {
        self.read_len
    }
}

impl<T: DirentHeader> DirentVisitor for DirentBufferReader<'_, T> {
    fn remaining_bytes(&self) -> Option<usize> {
        Some(self.writer.avail())
    }

    fn visit(&mut self, name: &str, ino: u64, type_: InodeType, offset: usize) -> Result<()> {
        self.records.clear();
        self.append(&DirentRef {
            name,
            ino,
            type_,
            offset,
        })?;
        self.read_len += self
            .writer
            .write_fallible(&mut VmReader::from(self.records.as_slice()))?;
        Ok(())
    }

    fn visit_slots(
        &mut self,
        entries: &mut dyn Iterator<Item = DirentRef<'_>>,
        next_slot: &mut usize,
    ) -> Result<()> {
        self.records.clear();
        let mut boundaries = [(0, 0); 32];
        let mut count = 0;
        for entry in entries {
            if let Err(err) = self.append(&entry) {
                self.flush_slots(&boundaries[..count], next_slot)?;
                return Err(err);
            }
            boundaries[count] = (self.records.len(), entry.offset + 1);
            count += 1;
            if count == boundaries.len() {
                self.flush_slots(&boundaries, next_slot)?;
                count = 0;
            }
        }
        self.flush_slots(&boundaries[..count], next_slot)
    }
}

#[repr(C, packed)]
#[derive(Clone, Copy, Debug, Pod)]
struct Dirent {
    d_ino: u64,
    d_off: u64,
    d_reclen: u16,
}

impl DirentHeader for Dirent {
    fn new(ino: u64, offset: u64, reclen: u16, _type_: InodeType) -> Self {
        Self {
            d_ino: ino,
            d_off: offset,
            d_reclen: reclen,
        }
    }
}

#[repr(C, packed)]
#[derive(Clone, Copy, Debug, Pod)]
struct Dirent64 {
    d_ino: u64,
    d_off: u64,
    d_reclen: u16,
    d_type: u8,
}

impl DirentHeader for Dirent64 {
    fn new(ino: u64, offset: u64, reclen: u16, type_: InodeType) -> Self {
        Self {
            d_ino: ino,
            d_off: offset,
            d_reclen: reclen,
            d_type: DirentType::from(type_) as u8,
        }
    }
}

#[expect(non_camel_case_types)]
#[repr(u8)]
#[derive(Clone, Copy, Debug)]
enum DirentType {
    DT_UNKNOWN = 0,
    DT_FIFO = 1,
    DT_CHR = 2,
    DT_DIR = 4,
    DT_BLK = 6,
    DT_REG = 8,
    DT_LNK = 10,
    DT_SOCK = 12,
    #[cfg_attr(target_arch = "x86_64", expect(dead_code))]
    DT_WHT = 14,
}

impl From<InodeType> for DirentType {
    fn from(type_: InodeType) -> Self {
        match type_ {
            InodeType::Unknown => DirentType::DT_UNKNOWN,
            InodeType::File => DirentType::DT_REG,
            InodeType::Dir => DirentType::DT_DIR,
            InodeType::SymLink => DirentType::DT_LNK,
            InodeType::CharDevice => DirentType::DT_CHR,
            InodeType::BlockDevice => DirentType::DT_BLK,
            InodeType::Socket => DirentType::DT_SOCK,
            InodeType::NamedPipe => DirentType::DT_FIFO,
        }
    }
}
