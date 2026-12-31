// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    fs::{
        self,
        file::{
            StatusFlags, SyncMode,
            file_table::{RawFileDesc, get_file_fast},
        },
    },
    prelude::*,
    util::{RwfFlags, VmReaderArray},
};

pub(super) fn sys_writev(
    raw_fd: RawFileDesc,
    io_vec_ptr: Vaddr,
    io_vec_count: usize,
    ctx: &Context,
) -> Result<SyscallReturn> {
    do_writev(raw_fd, io_vec_ptr, io_vec_count, None, 0, ctx)
}

pub(super) fn sys_pwritev(
    raw_fd: RawFileDesc,
    io_vec_ptr: Vaddr,
    io_vec_count: usize,
    offset_low: u64,
    _offset_high: u64,
    ctx: &Context,
) -> Result<SyscallReturn> {
    // Both supported ABIs pass the entire signed offset in the low word.
    let offset = usize::try_from(offset_low.cast_signed()).map_err(|_| Errno::EINVAL)?;
    do_writev(raw_fd, io_vec_ptr, io_vec_count, Some(offset), 0, ctx)
}

pub(super) fn sys_pwritev2(
    raw_fd: RawFileDesc,
    io_vec_ptr: Vaddr,
    io_vec_count: usize,
    offset_low: u64,
    _offset_high: u64,
    flags: u32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let position = match offset_low.cast_signed() {
        -1 => None,
        offset => Some(usize::try_from(offset).map_err(|_| Errno::EINVAL)?),
    };
    do_writev(raw_fd, io_vec_ptr, io_vec_count, position, flags, ctx)
}

fn do_writev(
    raw_fd: RawFileDesc,
    io_vec_ptr: Vaddr,
    io_vec_count: usize,
    position: Option<usize>,
    flags: u32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, raw_fd.try_into()?);
    if !file.access_mode().is_writable() || file.status_flags().contains(StatusFlags::O_PATH) {
        return_errno!(Errno::EBADF);
    }
    let user_space = ctx.user_space();
    let mut array = VmReaderArray::from_user_io_vecs(&user_space, io_vec_ptr, io_vec_count)?;
    let readers = array.readers_mut();
    if readers.is_empty() {
        // Positional writes must still reject nonseekable descriptors.
        if let Some(start) = position {
            file.write_at(start, &mut VmReader::from([].as_slice()).to_fallible())?;
        }
        return Ok(SyscallReturn::Return(0));
    }

    let flags = RwfFlags::parse(flags)?;
    let written = file.write_vectored(position, &mut array, flags.append_override())?;
    if written != 0 {
        fs::vfs::notify::on_modify(&file);
        let status = file.status_flags();
        let full = flags.contains(RwfFlags::SYNC) || status.contains(StatusFlags::O_SYNC);
        if (full || flags.contains(RwfFlags::DSYNC) || status.contains(StatusFlags::O_DSYNC))
            && file.path().inode().type_().is_regular_file()
        {
            file.sync(if full { SyncMode::Full } else { SyncMode::Data })?;
        }
    }
    Ok(SyscallReturn::Return(written as _))
}
