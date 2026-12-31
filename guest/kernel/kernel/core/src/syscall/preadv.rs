// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    fs::{
        self,
        file::{
            StatusFlags,
            file_table::{RawFileDesc, get_file_fast},
        },
    },
    prelude::*,
    util::{RwfFlags, VmWriterArray},
};

pub(super) fn sys_readv(
    raw_fd: RawFileDesc,
    io_vec_ptr: Vaddr,
    io_vec_count: usize,
    ctx: &Context,
) -> Result<SyscallReturn> {
    do_readv(raw_fd, io_vec_ptr, io_vec_count, None, 0, ctx)
}

pub(super) fn sys_preadv(
    raw_fd: RawFileDesc,
    io_vec_ptr: Vaddr,
    io_vec_count: usize,
    offset_low: u64,
    _offset_high: u64,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let offset = usize::try_from(offset_low.cast_signed()).map_err(|_| Errno::EINVAL)?;
    do_readv(raw_fd, io_vec_ptr, io_vec_count, Some(offset), 0, ctx)
}

pub(super) fn sys_preadv2(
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
    do_readv(raw_fd, io_vec_ptr, io_vec_count, position, flags, ctx)
}

fn do_readv(
    raw_fd: RawFileDesc,
    io_vec_ptr: Vaddr,
    io_vec_count: usize,
    position: Option<usize>,
    flags: u32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, raw_fd.try_into()?);
    if !file.access_mode().is_readable() || file.status_flags().contains(StatusFlags::O_PATH) {
        return_errno!(Errno::EBADF);
    }
    let user_space = ctx.user_space();
    let mut array = VmWriterArray::from_user_io_vecs(&user_space, io_vec_ptr, io_vec_count)?;
    if array.writers_mut().is_empty() {
        if let Some(start) = position {
            file.read_at(start, &mut VmWriter::from([].as_mut_slice()).to_fallible())?;
        }
        return Ok(SyscallReturn::Return(0));
    }

    RwfFlags::parse(flags)?;
    let total_len = file.read_vectored(position, &mut array)?;
    if total_len > 0 {
        fs::vfs::notify::on_access(&file);
    }
    Ok(SyscallReturn::Return(total_len as _))
}
