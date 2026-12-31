// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::{
    fs::{
        self,
        file::{
            FileLike, InodeType, SeekFrom, StatusFlags,
            file_table::{RawFileDesc, WithFileTable},
        },
    },
    prelude::*,
};

pub(super) fn sys_copy_file_range(
    fd_in: RawFileDesc,
    off_in: Vaddr,
    fd_out: RawFileDesc,
    off_out: Vaddr,
    len: usize,
    flags: u32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let (src, dst) = ctx
        .thread_local
        .borrow_file_table_mut()
        .read_with(|files| {
            let src = files.get_file(fd_in.try_into()?)?.clone();
            let dst = files.get_file(fd_out.try_into()?)?.clone();
            Ok::<_, Error>((src, dst))
        })?;
    let space = ctx.user_space();
    let offset = |ptr| -> Result<Option<i64>> {
        if ptr == 0 {
            Ok(None)
        } else {
            Ok(Some(space.read_val(ptr)?))
        }
    };
    let start = offset(off_in)?;
    let end = offset(off_out)?;
    if flags != 0 {
        return_errno!(Errno::EINVAL);
    }
    let input = src.path().inode();
    let output = dst.path().inode();
    if input.type_() == InodeType::Dir || output.type_() == InodeType::Dir {
        return_errno!(Errno::EISDIR);
    }
    if !input.type_().is_regular_file() || !output.type_().is_regular_file() {
        return_errno!(Errno::EINVAL);
    }
    if !src.access_mode().is_readable()
        || !dst.access_mode().is_writable()
        || src.status_flags().contains(StatusFlags::O_PATH)
        || dst
            .status_flags()
            .intersects(StatusFlags::O_APPEND | StatusFlags::O_PATH)
    {
        return_errno!(Errno::EBADF);
    }
    if !Arc::ptr_eq(&input.fs(), &output.fs()) {
        return_errno!(Errno::EXDEV);
    }
    let position = |file: &dyn FileLike, explicit: Option<i64>| -> Result<usize> {
        match explicit {
            Some(value) => usize::try_from(value).map_err(|_| Error::new(Errno::EINVAL)),
            None => file.seek(SeekFrom::Current(0)),
        }
    };
    let from = position(src.as_ref(), start)?;
    let to = position(dst.as_ref(), end)?;
    if from.checked_add(len).is_none() || to.checked_add(len).is_none() {
        return_errno!(Errno::EOVERFLOW);
    }
    let count = len.min(input.size().saturating_sub(from));
    if input.ino() == output.ino() && from.abs_diff(to) < count {
        return_errno!(Errno::EINVAL);
    }
    if count == 0 {
        return Ok(SyscallReturn::Return(0));
    }
    let count = count
        .min(0x7fff_f000)
        .min((i64::MAX as usize).saturating_sub(to));
    if count == 0 {
        return_errno!(Errno::EFBIG);
    }

    let mut buf = vec![0; PAGE_SIZE.min(count)];
    let mut copied = 0;
    while copied < count {
        let size = buf.len().min(count - copied);
        let result = src
            .read_bytes_at(from + copied, &mut buf[..size])
            .and_then(|read| {
                if read == 0 {
                    return Ok((0, 0));
                }
                dst.write_bytes_at(to + copied, &buf[..read])
                    .map(|written| (read, written))
            });
        match result {
            Ok((read, written)) => {
                copied += written;
                if written == 0 || written < read {
                    break;
                }
            }
            Err(err) if copied == 0 => return Err(err),
            Err(_) => break,
        }
    }
    if copied > 0 {
        fs::vfs::notify::on_access(&src);
        fs::vfs::notify::on_modify(&dst);
        let advance = |file: &dyn FileLike, ptr, pos: usize| -> Result<()> {
            if ptr == 0 {
                file.seek(SeekFrom::Start(pos + copied))?;
            } else {
                space.write_val(ptr, &(pos + copied))?;
            }
            Ok(())
        };
        let read_offset = advance(src.as_ref(), off_in, from);
        let write_offset = advance(dst.as_ref(), off_out, to);
        read_offset?;
        write_offset?;
    }
    Ok(SyscallReturn::Return(copied as _))
}
