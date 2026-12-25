// SPDX-License-Identifier: MPL-2.0

use super::{support::*, *};
use std::{
    fs::File,
    os::{
        fd::AsRawFd,
        unix::fs::{FileExt, FileTypeExt, MetadataExt, PermissionsExt, symlink},
    },
    ptr,
};

pub(super) fn register(s: &mut Suite) {
    s.contract("syscall/getcwd/deleted-directory", Scope::Portable, || {
        let dir = scratch()?;
        let path = dir.path().join("cwd");
        fs::create_dir(&path)?;
        env::set_current_dir(&path)?;
        ensure!(env::current_dir()? == path);
        ensure!(wait(child(|| Ok(fs::remove_dir(&path)?))?, 0)? == 0);
        ensure!(env::current_dir().unwrap_err().raw_os_error() == Some(libc::ENOENT));
        fs::create_dir(&path)?;
        ensure!(env::current_dir().unwrap_err().raw_os_error() == Some(libc::ENOENT));
        env::set_current_dir(&path)?;
        ensure!(env::current_dir()? == path);
        Ok(())
    });
    for cross in [true, false] {
        s.contract(
            format!("syscall/getcwd/rename-cross-{cross}"),
            Scope::Portable,
            move || {
                let dir = scratch()?;
                let src = dir.path().join("source");
                let dst = dir.path().join(if cross {
                    "other/destination"
                } else {
                    "destination"
                });
                fs::create_dir(&src)?;
                fs::create_dir_all(&dst)?;
                env::set_current_dir(&dst)?;
                fs::rename(&src, &dst)?;
                ensure!(env::current_dir().unwrap_err().raw_os_error() == Some(libc::ENOENT));
                env::set_current_dir(&dst)?;
                fs::rename(&dst, &src)?;
                ensure!(env::current_dir()? == src);
                fs::create_dir(src.join("child"))?;
                ensure!(fs::remove_dir(&src).unwrap_err().raw_os_error() == Some(libc::ENOTEMPTY));
                ensure!(env::current_dir()? == src);
                Ok(())
            },
        );
    }
    s.contract("virtiofs/root/nonroot-first-write", Scope::Staged, || {
        let check_parent = || -> Result<()> {
            let m = fs::metadata("/image-tmp")?;
            let observed = (m.uid(), m.gid(), m.mode() & 0o7777);
            ensure!(
                observed == (0, 0, 0o1777),
                "image-tmp uid/gid/mode: {observed:?}"
            );
            Ok(())
        };
        check_parent().context("before copy-up")?;
        nobody()?;
        let f = tempfile::NamedTempFile::new_in("/image-tmp").context("create as nobody")?;
        ensure!(f.as_file().metadata()?.uid() == 65534);
        for path in [Path::new("/image-tmp"), f.path()] {
            ensure!(
                std::os::unix::fs::chown(path, Some(1234), None)
                    .unwrap_err()
                    .kind()
                    == io::ErrorKind::PermissionDenied
            );
        }
        f.close().context("unlink as nobody")?;
        check_parent().context("after copy-up")
    });
    s.contract("virtiofs/root/distinct-device", Scope::GuestPair, || {
        let root = File::open("/")?.metadata()?;
        let share = File::open("/readonly")?.metadata()?;
        let again = fs::metadata("/")?;
        ensure!(root.is_dir() && share.is_dir() && root.dev() != share.dev());
        ensure!((root.dev(), root.ino()) == (again.dev(), again.ino()));
        Ok(())
    });
    s.contract("vfs/fifo/unlink-and-reuse", Scope::Portable, fifo);
    s.contract("vfs/xattr/alias-replacement", Scope::Portable, attributes);
    s.contract("vfs/xattr/dangling-link", Scope::Portable, dangling);
    s.contract("syscall/mincore/anonymous-hole", Scope::Portable, anonymous);
    s.contract("virtiofs/mincore/evict-and-read", Scope::Staged, evict);
}

fn fifo() -> Result<()> {
    let dir = tempfile::tempdir_in("/work")?;
    env::set_current_dir(dir.path())?;
    // SAFETY: umask, paths and descriptors are private to this case.
    unsafe {
        libc::umask(0o027);
        let name = c"tokens".as_ptr();
        ok(libc::mkfifo(name, 0o666))?;
        let st = fs::metadata("tokens")?;
        ensure!(st.file_type().is_fifo() && st.mode() & 0o777 == 0o640);
        ensure!(rc(libc::mkfifo(name, 0o600).into()) == -i64::from(libc::EEXIST));
        let write = libc::O_WRONLY | libc::O_NONBLOCK;
        ensure!(rc(libc::open(name, write).into()) == -i64::from(libc::ENXIO));
        let mut f = owned(libc::open(name, libc::O_RDWR))?;
        f.write_all(b"+")?;
        let pid = fork()?;
        if pid == 0 {
            drop(f);
            let _ = libc::alarm(5);
            let result = File::open("tokens").and_then(|r| read_once(&r, 1));
            libc::_exit(i32::from(!result.is_ok_and(|data| data == b"+")));
        }
        ensure!(wait(pid, 0)? == 0);
        fs::rename("tokens", "renamed")?;
        fs::set_permissions("renamed", fs::Permissions::from_mode(0o600))?;
        ensure!(fs::metadata("renamed")?.mode() & 0o777 == 0o600);
        fs::remove_file("renamed")?;
        let new = c"renamed".as_ptr();
        ok(libc::mkfifo(new, 0o600))?;
        ensure!(rc(libc::open(new, write).into()) == -i64::from(libc::ENXIO));
        f.write_all(b"x")?;
        ensure!(read_once(&f, 1)? == b"x");
        fs::remove_file("renamed")?;
    }
    Ok(())
}

fn attributes() -> Result<()> {
    let dir = tempfile::tempdir_in("/work")?;
    env::set_current_dir(dir.path())?;
    let mut file = File::create_new("file")?;
    file.write_all(b"abc")?;
    let fd = file.as_raw_fd();
    let key = c"user.probe";
    let size = key.to_bytes_with_nul().len();
    let alias = c"alias".as_ptr();
    let value: Vec<_> = (0..1024).map(|i| i as u8).collect();
    let mut out = [0u8; 1024];
    // SAFETY: key and paths are NUL-terminated, and every buffer length
    // is bounded by its allocation.
    unsafe {
        let k = key.as_ptr();
        let buf = out.as_mut_ptr().cast();
        ok(libc::fsetxattr(
            fd,
            k,
            value.as_ptr().cast(),
            1024,
            libc::XATTR_CREATE,
        ))?;
        file.sync_all()?;
        fs::hard_link("file", "alias")?;
        fs::rename("file", "moved")?;
        ensure!(libc::getxattr(alias, k, ptr::null_mut(), 0) == 1024);
        ensure!(
            rc(libc::lgetxattr(c"moved".as_ptr(), k, buf, 1023) as _) == -i64::from(libc::ERANGE)
        );
        ensure!(libc::getxattr(alias, k, buf, 1024) == 1024 && out[..] == value);
        ensure!(libc::flistxattr(fd, ptr::null_mut(), 0) == size as isize);
        ensure!(
            libc::listxattr(alias, buf.cast(), size) == size as isize
                && &out[..size] == key.to_bytes_with_nul()
        );
        fs::remove_file("moved")?;
        ok(libc::setxattr(
            alias,
            k,
            b"x".as_ptr().cast(),
            1,
            libc::XATTR_REPLACE,
        ))?;
        ensure!(libc::fgetxattr(fd, k, buf, 1024) == 1 && out[0] == b'x');
        fs::remove_file("alias")?;
        let replacement = File::create_new("alias")?;
        let new = replacement.as_raw_fd();
        ok(libc::fsetxattr(
            new,
            k,
            b"new".as_ptr().cast(),
            3,
            libc::XATTR_CREATE,
        ))?;
        ensure!(
            libc::flistxattr(fd, buf.cast(), 1024) == size as isize
                && &out[..size] == key.to_bytes_with_nul()
        );
        ensure!(libc::fgetxattr(fd, k, buf, 1024) == 1 && out[0] == b'x');
        ok(libc::fsetxattr(
            fd,
            k,
            c"".as_ptr().cast(),
            0,
            libc::XATTR_REPLACE,
        ))?;
        ensure!(libc::fgetxattr(fd, k, buf, 1024) == 0);
        ok(libc::fremovexattr(fd, k))?;
        ensure!(rc(libc::fgetxattr(fd, k, buf, 1024) as _) == -i64::from(libc::ENODATA));
        ensure!(libc::fgetxattr(new, k, buf, 1024) == 3 && &out[..3] == b"new");
    }
    Ok(())
}

fn dangling() -> Result<()> {
    let dir = tempfile::tempdir_in("/work")?;
    env::set_current_dir(dir.path())?;
    symlink("missing", "link")?;
    fs::rename("link", "new")?;
    let (link, key) = (c"new".as_ptr(), c"user.probe".as_ptr());
    let mut out = [0u8; 1024];
    unsafe {
        ensure!(
            rc(libc::lsetxattr(link, key, b"x".as_ptr().cast(), 1, 0).into())
                == -i64::from(libc::EPERM)
        );
        ensure!(
            rc(libc::lgetxattr(link, key, out.as_mut_ptr().cast(), 1024) as _)
                == -i64::from(libc::ENODATA)
        );
        ensure!(libc::llistxattr(link, out.as_mut_ptr().cast(), 1024) == 0);
        ensure!(rc(libc::lremovexattr(link, key).into()) == -i64::from(libc::EPERM));
        let times = [12345, 34567].map(|tv_sec| libc::timespec { tv_sec, tv_nsec: 0 });
        ok(libc::utimensat(
            libc::AT_FDCWD,
            link,
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        ))?;
    }
    let m = fs::symlink_metadata("new")?;
    ensure!(m.mtime() == 34567 && m.atime() == 12345);
    ensure!(fs::metadata("new").unwrap_err().raw_os_error() == Some(libc::ENOENT));
    Ok(())
}

fn anonymous() -> Result<()> {
    let p = page();
    let mut v = [0u8; 3];
    // SAFETY: mincore has one result byte per page. Only the middle page is
    // touched, before it is removed to create the hole.
    unsafe {
        let base = libc::mmap(
            ptr::null_mut(),
            3 * p,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        );
        ensure!(base != libc::MAP_FAILED);
        let middle = base.cast::<u8>().add(p);
        ensure!(
            rc(libc::mincore(base.byte_add(1), 1, v.as_mut_ptr()).into())
                == -i64::from(libc::EINVAL)
        );
        ok(libc::mincore(base, 0, v.as_mut_ptr()))?;
        middle.write_volatile(1);
        ok(libc::mincore(base, 2 * p + 1, v.as_mut_ptr()))?;
        ensure!(v.map(|b| b & 1) == [0, 1, 0]);
        ok(libc::munmap(middle.cast(), p))?;
        ensure!(rc(libc::mincore(base, 3 * p, v.as_mut_ptr()).into()) == -i64::from(libc::ENOMEM));
        ok(libc::munmap(base, 3 * p))?;
    }
    Ok(())
}

fn evict() -> Result<()> {
    let f = File::create_new("/work/residency")?;
    let fd = f.as_raw_fd();
    let p = page() as i64;
    let resident = |offset| -> Result<bool> {
        // SAFETY: mincore queries one mapped page without faulting it in.
        unsafe {
            let mut v = 0;
            let addr = libc::mmap(
                ptr::null_mut(),
                page(),
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd,
                offset,
            );
            ensure!(addr != libc::MAP_FAILED);
            ok(libc::mincore(addr, page(), &mut v))?;
            ok(libc::munmap(addr, page()))?;
            Ok(v & 1 != 0)
        }
    };
    let advise =
        |start, len| unsafe { libc::posix_fadvise(fd, start, len, libc::POSIX_FADV_DONTNEED) };
    ensure!(f.write_at(b"a", 0)? == 1 && resident(0)?);
    ensure!(f.write_at(b"b", p as u64)? == 1);
    f.sync_all()?;
    ensure!(advise(1, p - 1) == 0 && resident(0)?);
    ensure!(advise(p, 0) == 0 && resident(0)? && !resident(p)?);
    let mut byte = [0];
    ensure!(f.read_at(&mut byte, p as u64)? == 1 && byte == *b"b" && resident(p)?);
    ensure!(advise(0, 0) == 0 && !resident(0)? && !resident(p)?);
    ensure!(f.read_at(&mut byte, 0)? == 1 && byte == *b"a");
    fs::remove_file("/work/residency")?;
    Ok(())
}
