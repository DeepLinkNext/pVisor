// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    fs::file::{
        SyncMode,
        file_table::{RawFileDesc, get_file_fast},
    },
    prelude::*,
};

pub(super) fn sys_fsync(raw_fd: RawFileDesc, ctx: &Context) -> Result<SyscallReturn> {
    debug!("raw_fd = {}", raw_fd);

    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, raw_fd.try_into()?);
    file.sync(SyncMode::Full)?;
    Ok(SyscallReturn::Return(0))
}

pub(super) fn sys_fdatasync(raw_fd: RawFileDesc, ctx: &Context) -> Result<SyscallReturn> {
    debug!("raw_fd = {}", raw_fd);

    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, raw_fd.try_into()?);
    file.sync(SyncMode::Data)?;
    Ok(SyscallReturn::Return(0))
}

pub(super) fn sys_sync_file_range(
    fd: RawFileDesc,
    offset: i64,
    len: i64,
    flags: u32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    use crate::fs::file::{InodeType, StatusFlags};
    const WAIT_BEFORE: u32 = 1;
    const WRITE: u32 = 2;
    const WAIT_AFTER: u32 = 4;

    let mut table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut table, fd.try_into()?);
    if file.status_flags().contains(StatusFlags::O_PATH) {
        return_errno!(Errno::EBADF);
    }
    if flags & !(WAIT_BEFORE | WRITE | WAIT_AFTER) != 0
        || offset < 0
        || len < 0
        || offset.checked_add(len).is_none()
    {
        return_errno!(Errno::EINVAL);
    }
    let inode = file.path().inode();
    if !matches!(
        inode.type_(),
        InodeType::File | InodeType::BlockDevice | InodeType::Dir | InodeType::SymLink
    ) {
        return_errno!(Errno::ESPIPE);
    }
    if flags != 0 {
        let end = if len == 0 { i64::MAX } else { offset + len };
        inode.sync_range(offset as usize..end as usize, flags & WRITE != 0)?;
    }
    Ok(SyscallReturn::Return(0))
}
