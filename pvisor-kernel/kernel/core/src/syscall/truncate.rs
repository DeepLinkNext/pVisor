// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    fs,
    fs::{
        file::file_table::{RawFileDesc, get_file_fast},
        utils::PATH_MAX,
        vfs::path::{AT_FDCWD, EmptyPathStr, FsPath},
    },
    prelude::*,
    process::rlimit::check_file_size,
};

pub(super) fn sys_ftruncate(
    raw_fd: RawFileDesc,
    len: isize,
    ctx: &Context,
) -> Result<SyscallReturn> {
    debug!("raw_fd = {}, length = {}", raw_fd, len);

    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, raw_fd.try_into()?);
    check_length(len)?;
    file.resize(len as usize)?;
    fs::vfs::notify::on_change(file.path());
    Ok(SyscallReturn::Return(0))
}

pub(super) fn sys_truncate(path_ptr: Vaddr, len: isize, ctx: &Context) -> Result<SyscallReturn> {
    let path_name = ctx.user_space().read_cstring(path_ptr, PATH_MAX)?;
    debug!("path = {:?}, length = {}", path_name, len);

    let dir_path = {
        let path_name = path_name.to_string_lossy();
        let fs_path = FsPath::from_fd_at(AT_FDCWD, &path_name, EmptyPathStr::Reject)?;
        ctx.thread_local
            .borrow_fs()
            .resolver()
            .read()
            .lookup(&fs_path)?
    };
    check_length(len)?;
    dir_path.resize(len as usize)?;
    fs::vfs::notify::on_change(&dir_path);
    Ok(SyscallReturn::Return(0))
}

fn check_length(len: isize) -> Result<()> {
    if len < 0 {
        return_errno_with_message!(Errno::EINVAL, "the length to truncate is negative");
    }

    check_file_size(len as usize)
}
