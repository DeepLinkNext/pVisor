// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    fs,
    fs::{
        file::{
            AccessMode, CreationFlags, FileLike, InodeHandle, InodeMode, OpenArgs, StatusFlags,
            file_table::{FdFlags, RawFileDesc},
        },
        vfs::{
            inode::HardLinkability,
            path::{AT_FDCWD, EmptyPathStr, FsPath, LookupResult, Path, PathResolver},
        },
    },
    prelude::*,
    syscall::constants::MAX_FILENAME_LEN,
    util::CopyCompat,
};

#[repr(C)]
#[derive(Clone, Copy, Pod)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

pub(super) fn sys_openat2(
    dirfd: RawFileDesc,
    path_addr: Vaddr,
    how_addr: Vaddr,
    size: usize,
    ctx: &Context,
) -> Result<SyscallReturn> {
    const RESOLVE_BENEATH: u64 = 0x08;
    if size < size_of::<OpenHow>() {
        return_errno!(Errno::EINVAL);
    }
    if size > PAGE_SIZE {
        return_errno!(Errno::E2BIG);
    }
    let how = ctx
        .user_space()
        .read_val_compat::<OpenHow>(how_addr, size)?;
    // Unlike openat, openat2 rejects unknown bits rather than silently dropping them.
    let largefile = if cfg!(target_arch = "aarch64") {
        1 << 17
    } else {
        1 << 15
    };
    let flags = u32::try_from(how.flags).map_err(|_| Errno::EINVAL)?;
    let valid = if flags & StatusFlags::O_PATH.bits() != 0 {
        StatusFlags::O_PATH.bits()
            | (CreationFlags::O_CLOEXEC | CreationFlags::O_DIRECTORY | CreationFlags::O_NOFOLLOW)
                .bits()
    } else {
        3 | largefile | CreationFlags::all().bits() | StatusFlags::all().bits()
    };
    if flags & !valid != 0 || how.resolve & !RESOLVE_BENEATH != 0 || how.mode & !0o7777 != 0 {
        return_errno!(Errno::EINVAL);
    }
    if how.mode != 0 && flags & (CreationFlags::O_CREAT | CreationFlags::O_TMPFILE).bits() == 0 {
        return_errno!(Errno::EINVAL);
    }
    open_at(
        dirfd,
        path_addr,
        flags,
        how.mode as u16,
        how.resolve == RESOLVE_BENEATH,
        ctx,
    )
}

pub(super) fn sys_openat(
    dirfd: RawFileDesc,
    path_addr: Vaddr,
    flags: u32,
    mode: u16,
    ctx: &Context,
) -> Result<SyscallReturn> {
    open_at(dirfd, path_addr, flags, mode, false, ctx)
}

fn open_at(
    dirfd: RawFileDesc,
    path_addr: Vaddr,
    flags: u32,
    mode: u16,
    beneath: bool,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let path = ctx.user_space().read_cstring(path_addr, MAX_FILENAME_LEN)?;
    debug!(
        "dirfd = {}, path = {:?}, flags = {}, mode = {}",
        dirfd, path, flags, mode
    );

    let file_handle = {
        let path = path.to_string_lossy();
        let fs_path = FsPath::from_fd_at(dirfd, path.as_ref(), EmptyPathStr::Reject)?;

        let fs_ref = ctx.thread_local.borrow_fs();
        let mask_mode = mode & !fs_ref.umask().get();

        let path_resolver = fs_ref.resolver().read();
        do_open(
            &path_resolver,
            &fs_path,
            flags,
            InodeMode::from_bits_truncate(mask_mode),
            beneath,
        )
        .map_err(|err| match err.error() {
            Errno::EINTR => Error::new(Errno::ERESTARTSYS),
            _ => err,
        })?
    };

    let fd = {
        let file_table = ctx.thread_local.borrow_file_table();
        let mut file_table_locked = file_table.unwrap().write();
        let fd_flags =
            if CreationFlags::from_bits_truncate(flags).contains(CreationFlags::O_CLOEXEC) {
                FdFlags::CLOEXEC
            } else {
                FdFlags::empty()
            };
        file_table_locked.insert(file_handle.clone(), fd_flags)
    };
    fs::vfs::notify::on_open(file_handle.common());
    Ok(SyscallReturn::Return(fd.into()))
}

pub(super) fn sys_open(
    path_addr: Vaddr,
    flags: u32,
    mode: u16,
    ctx: &Context,
) -> Result<SyscallReturn> {
    sys_openat(AT_FDCWD, path_addr, flags, mode, ctx)
}

pub(super) fn sys_creat(path_addr: Vaddr, mode: u16, ctx: &Context) -> Result<SyscallReturn> {
    let flags =
        AccessMode::O_WRONLY as u32 | CreationFlags::O_CREAT.bits() | CreationFlags::O_TRUNC.bits();
    sys_openat(AT_FDCWD, path_addr, flags, mode, ctx)
}

fn do_open(
    path_resolver: &PathResolver,
    fs_path: &FsPath,
    flags: u32,
    mode: InodeMode,
    beneath: bool,
) -> Result<Arc<dyn FileLike>> {
    let open_args = OpenArgs::from_flags_and_mode(flags, mode)?;
    let (lookup_res, observed) = path_resolver.lookup_for_open(fs_path, &open_args, beneath)?;

    if open_args.is_tmpfile() {
        return do_open_tmpfile(lookup_res.into_path()?, &open_args);
    }

    let file_handle: Arc<dyn FileLike> = match lookup_res {
        LookupResult::Resolved(path) => Arc::new(path.open_observed(open_args, observed)?),
        LookupResult::AtParent(result) => {
            if !open_args.creation_flags.contains(CreationFlags::O_CREAT)
                || open_args.status_flags.contains(StatusFlags::O_PATH)
            {
                return_errno_with_message!(Errno::ENOENT, "the file does not exist");
            }
            if result.target_is_dir() {
                return_errno_with_message!(
                    Errno::EISDIR,
                    "O_CREAT is specified but the file is a directory"
                );
            }

            Arc::new(result.create_open(open_args)?)
        }
    };

    Ok(file_handle)
}

fn do_open_tmpfile(dir_path: Path, open_args: &OpenArgs) -> Result<Arc<dyn FileLike>> {
    // `O_EXCL` with `O_TMPFILE` is allowed by Linux, but it prevents the tmpfile
    // from being linked later by `linkat(..., AT_EMPTY_PATH)`.
    // Reference: <https://man7.org/linux/man-pages/man2/open.2.html>.
    let hard_linkability = if open_args.creation_flags.contains(CreationFlags::O_EXCL) {
        HardLinkability::Unlinkable
    } else {
        HardLinkability::Linkable
    };
    let tmpfile_path = dir_path.create_tmpfile(open_args.inode_mode, hard_linkability)?;

    Ok(Arc::new(InodeHandle::new_unchecked_access(
        tmpfile_path,
        open_args.access_mode,
        open_args.status_flags,
    )?))
}
