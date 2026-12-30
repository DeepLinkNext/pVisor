// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    fs::file::file_table::{RawFileDesc, get_file_fast},
    prelude::*,
};

#[repr(i32)]
#[derive(Debug, TryFromInt)]
enum FadviseBehavior {
    Normal = 0,
    Random = 1,
    Sequential = 2,
    Willneed = 3,
    Dontneed = 4,
    Noreuse = 5,
}

pub(super) fn sys_fadvise64(
    raw_fd: RawFileDesc,
    offset: usize,
    len: usize,
    advice: i32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let behavior = FadviseBehavior::try_from(advice)
        .map_err(|_| Error::with_message(Errno::EINVAL, "invalid fadvise behavior:"))?;

    debug!(
        "raw_fd={}, offset={}, len={}, behavior={:?}",
        raw_fd, offset, len, behavior
    );

    let mut file_table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut file_table, raw_fd.try_into()?);
    if (len as isize) < 0 {
        return_errno!(Errno::EINVAL);
    }

    match behavior {
        FadviseBehavior::Normal => {
            debug!("POSIX_FADV_NORMAL is ignored");
        }
        FadviseBehavior::Random => {
            debug!("POSIX_FADV_RANDOM is ignored");
        }
        FadviseBehavior::Sequential => {
            debug!("POSIX_FADV_SEQUENTIAL is ignored");
        }
        FadviseBehavior::Willneed => {
            prefetch(file.path().inode().as_ref(), offset, len);
        }
        FadviseBehavior::Dontneed => {
            let end = if len == 0 {
                usize::MAX
            } else {
                offset.saturating_add(len)
            };
            file.path().inode().advise_dontneed(offset..end);
        }
        FadviseBehavior::Noreuse => {
            debug!("POSIX_FADV_NOREUSE is ignored");
        }
    }

    Ok(SyscallReturn::Return(0))
}

pub(super) fn sys_readahead(
    fd: RawFileDesc,
    offset: i64,
    count: usize,
    ctx: &Context,
) -> Result<SyscallReturn> {
    use crate::fs::file::{InodeType, StatusFlags};

    let mut table = ctx.thread_local.borrow_file_table_mut();
    let file = get_file_fast!(&mut table, fd.try_into()?);
    if file.status_flags().contains(StatusFlags::O_PATH) || !file.access_mode().is_readable() {
        return_errno!(Errno::EBADF);
    }
    let inode = file.path().inode();
    if !matches!(inode.type_(), InodeType::File | InodeType::BlockDevice)
        || count > i64::MAX as usize
    {
        return_errno!(Errno::EINVAL);
    }
    if offset >= 0 {
        prefetch(inode.as_ref(), offset as usize, count);
    }
    Ok(SyscallReturn::Return(0))
}

fn prefetch(inode: &dyn crate::fs::vfs::inode::Inode, offset: usize, count: usize) {
    const WINDOW_PAGES: usize = 32;
    let size = inode.size();
    if offset >= size {
        return;
    }
    let Some(cache) = inode.page_cache() else {
        return;
    };
    let end = if count == 0 {
        size
    } else {
        size.min(offset.saturating_add(count))
    };
    let first = offset / PAGE_SIZE;
    let limit = end
        .min(cache.size())
        .div_ceil(PAGE_SIZE)
        .min(first + WINDOW_PAGES);
    // A hint must not turn a cache miss or an I/O error into a failed read.
    if first < limit {
        let _ = cache.fill_fault_window(first..limit);
    }
}
