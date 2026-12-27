// SPDX-License-Identifier: MPL-2.0

use super::{support::*, *};
use std::{
    ffi::CStr,
    fs::File,
    io::{Seek, SeekFrom, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{FileExt, MetadataExt, PermissionsExt},
    },
    ptr,
};

mod directory;

pub(super) fn register(s: &mut Suite) {
    directory::register(s);
    for (item, opt) in [
        ("invalid-octal", c"mode=0899"),
        ("invalid-uid", c"uid=4294967295"),
    ] {
        s.case(format!("tmpfs/mount/{item}"), -libc::EINVAL, move || {
            Ok(json!(mount(c"tmpfs", opt)))
        });
    }
    s.contract("tmpfs/mount/owner-mode", Scope::Portable, || {
        mounted(c"tmpfs", c"size=1m,mode=1770,uid=123,gid=456", || {
            metadata("/tmp", 0o1770, 123, 456)
        })
    });
    s.contract("devfs/pts/limit-one", Scope::Portable, || {
        mounted(
            c"devpts",
            c"newinstance,ptmxmode=0666,uid=1001,gid=44,mode=0620,max=1",
            || {
                metadata("/tmp/ptmx", 0o666, 0, 0)?;
                let _master = ptmx()?;
                metadata("/tmp/0", 0o620, 1001, 44)?;
                ensure!(ptmx().unwrap_err().raw_os_error() == Some(libc::ENOSPC));
                Ok(())
            },
        )
    });
    s.contract("devfs/pts/limit-zero", Scope::Portable, || {
        mounted(c"devpts", c"newinstance,max=0", || {
            metadata("/tmp/ptmx", 0, 0, 0)?;
            drop(ptmx()?);
            Ok(())
        })
    });
    s.contract("tmpfs/sticky/foreign-entries", Scope::Portable, sticky);
    s.contract("devfs/shm/nonroot-create", Scope::Portable, shared_memory);
    s.contract(
        "syscall/memfd_create/nonroot-seal-write",
        Scope::Portable,
        memfd,
    );
    for n in [0, 1, 7, 8, 9, 31, 64, page()] {
        s.contract(
            format!("tmpfs/copy/valid-prefix-{n}"),
            Scope::Portable,
            move || prefix(n, false),
        );
    }
    // Linux 6.14 and 7.3 can charge a zero-filled page on EFAULT. Both
    // pVisor guests additionally promise not to consume a block in this case.
    s.contract(
        "tmpfs/copy/failed-write-preserves-hole",
        Scope::GuestPair,
        || prefix(page(), true),
    );
    for (name, cut) in [
        ("before-page", page() - 1),
        ("at-page", page()),
        ("after-page", page() + 1),
    ] {
        s.contract(
            format!("tmpfs/truncate/regrow-{name}"),
            Scope::Portable,
            move || regrow(cut),
        );
    }
    for len in [0, 1, 7, 8, 9, 63, 64, page() - 1, page(), page() + 1] {
        s.contract(
            format!("tmpfs/copy/alignment-{len}"),
            Scope::Portable,
            move || {
                let f = tempfile::tempfile_in("/dev/shm")?;
                let src: Vec<u8> = (0..page() + 16).map(|i| 1 + (i % 127) as u8).collect();
                let mut dst = vec![0xa6; src.len()];
                for from in 0..8 {
                    for to in 0..8 {
                        dst.fill(0xa6);
                        let bytes = &src[from..from + len];
                        ensure!(f.write_at(bytes, 0)? == len);
                        ensure!(f.read_at(&mut dst[to..to + len], 0)? == len);
                        ensure!(
                            &dst[to..to + len] == bytes
                                && dst[to + len] == 0xa6
                                && (to == 0 || dst[to - 1] == 0xa6)
                        );
                    }
                }
                Ok(())
            },
        );
    }
}

fn metadata(path: &str, mode: u32, uid: u32, gid: u32) -> Result<()> {
    let m = fs::metadata(path)?;
    ensure!(
        (m.mode() & 0o7777, m.uid(), m.gid()) == (mode, uid, gid),
        "{path}: {m:?}"
    );
    Ok(())
}

fn ptmx() -> io::Result<File> {
    // SAFETY: a successful open transfers a fresh descriptor.
    unsafe {
        owned(libc::open(
            c"/tmp/ptmx".as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY,
        ))
    }
}

fn mount(kind: &CStr, opt: &CStr) -> i64 {
    // SAFETY: only called in a disposable guest, with live C strings.
    unsafe {
        rc(libc::mount(
            kind.as_ptr(),
            c"/tmp".as_ptr(),
            kind.as_ptr(),
            0,
            opt.as_ptr().cast(),
        )
        .into())
    }
}

pub(super) fn mounted(kind: &CStr, opt: &CStr, test: impl FnOnce() -> Result<()>) -> Result<()> {
    ensure!(mount(kind, opt) == 0, "mount {kind:?} {opt:?}");
    let result = test();
    ok(unsafe { libc::umount(c"/tmp".as_ptr()) })?;
    result
}

fn sticky() -> Result<()> {
    let dir = scratch()?;
    let root = dir.path();
    fs::set_permissions(root, fs::Permissions::from_mode(0o1777))?;
    File::create_new(root.join("other"))?;
    fs::create_dir(root.join("other-dir"))?;
    let owned = root.join("owned");
    fs::create_dir(&owned)?;
    File::create_new(owned.join("other"))?;
    std::os::unix::fs::chown(&owned, Some(12345), Some(12345))?;
    fs::set_permissions(&owned, fs::Permissions::from_mode(0o1777))?;
    let pid = child(|| {
        unprivileged()?;
        for result in [
            fs::remove_file(root.join("other")),
            fs::remove_dir(root.join("other-dir")),
            fs::rename(root.join("other"), root.join("moved")),
        ] {
            ensure!(result.unwrap_err().raw_os_error() == Some(libc::EPERM));
        }
        fs::remove_file(owned.join("other"))?;
        Ok(())
    })?;
    ensure!(wait(pid, 0)? == 0 && root.join("other").is_file() && root.join("other-dir").is_dir());
    ensure!(!root.join("moved").try_exists()? && !owned.join("other").try_exists()?);
    dir.close()?;
    Ok(())
}

fn shared_memory() -> Result<()> {
    unprivileged()?;
    // SAFETY: fresh guest, exclusive creation, POSIX names and handles stay
    // valid until their matching unlink and close.
    unsafe {
        let fd = owned(libc::shm_open(
            c"/own".as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
            0o600,
        ))?;
        fd.set_len(4096)?;
        ok(libc::shm_unlink(c"/own".as_ptr()))?;
        let sem = libc::sem_open(
            c"/own-sem".as_ptr(),
            libc::O_CREAT | libc::O_EXCL,
            0o600u32,
            1u32,
        );
        ensure!(
            sem != libc::SEM_FAILED,
            "sem_open: {}",
            io::Error::last_os_error()
        );
        ok(libc::sem_trywait(sem))?;
        ok(libc::sem_close(sem))?;
        ok(libc::sem_unlink(c"/own-sem".as_ptr()))?;
        fs::create_dir("/dev/shm/own-dir")?;
        fs::remove_dir("/dev/shm/own-dir")?;
        drop(owned(libc::open(
            c"/dev/shm".as_ptr(),
            libc::O_TMPFILE | libc::O_RDWR,
            0o600u32,
        ))?);
    }
    Ok(())
}

fn memfd() -> Result<()> {
    unprivileged()?;
    // SAFETY: MAP_FIXED targets only this case's own mapping.
    unsafe {
        let f = owned(libc::memfd_create(
            c"permissions".as_ptr(),
            libc::MFD_ALLOW_SEALING,
        ))?;
        let m = f.metadata()?;
        ensure!((m.uid(), m.gid(), m.nlink()) == (12345, 12345, 0));
        let fd = f.as_raw_fd();
        ok(libc::fchmod(fd, 0o600))?;
        drop(
            File::options()
                .read(true)
                .write(true)
                .open(format!("/proc/self/fd/{fd}"))?,
        );
        f.set_len(page() as u64)?;
        ok(libc::fcntl(fd, libc::F_ADD_SEALS, libc::F_SEAL_WRITE))?;
        let view = libc::mmap(
            ptr::null_mut(),
            page(),
            libc::PROT_READ,
            libc::MAP_SHARED,
            fd,
            0,
        );
        ensure!(view != libc::MAP_FAILED && view.cast::<u8>().read_volatile() == 0);
        ensure!(
            rc(libc::mprotect(view, page(), libc::PROT_READ | libc::PROT_WRITE).into())
                == -i64::from(libc::EACCES)
        );
        ensure!(
            libc::mmap(
                view,
                page(),
                libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_FIXED,
                fd,
                0
            ) == libc::MAP_FAILED
        );
        ensure!(io::Error::last_os_error().raw_os_error() == Some(libc::EPERM));
        ensure!(view.cast::<u8>().read_volatile() == 0);
        ok(libc::munmap(view, page()))?;
    }
    Ok(())
}

fn regrow(cut: usize) -> Result<()> {
    let mut file = tempfile::tempfile_in("/dev/shm")?;
    let mut alias = file.try_clone()?;
    let mut expected: Vec<u8> = (0..2 * page()).map(|i| (i % 251 + 1) as u8).collect();
    file.write_all(&expected)?;
    let end = expected.len() as u64;
    alias.set_len(cut as u64)?;
    ensure!(file.metadata()?.len() == cut as u64 && file.stream_position()? == end);
    let mut actual = vec![0xff; expected.len()];
    ensure!(file.read_at(&mut actual, cut as u64)? == 0);
    file.set_len(end)?;
    ensure!(alias.metadata()?.len() == end && alias.stream_position()? == end);
    alias.read_exact_at(&mut actual, 0)?;
    expected[cut..].fill(0);
    ensure!(
        actual == expected,
        "incorrect prefix or regrown tail at {cut}"
    );
    Ok(())
}

fn prefix(n: usize, check_hole: bool) -> Result<()> {
    let len = page();
    let region = Guard::new()?;
    let f = tempfile::tempfile_in("/dev/shm")?;
    let fd = f.as_raw_fd();
    // SAFETY: only raw syscall buffers extend into the protected page.
    unsafe {
        let guard = region.end;
        let base = guard.sub(len);
        let start = guard.sub(n);
        let expected = if n == 0 {
            -i64::from(libc::EFAULT)
        } else {
            n as i64
        };
        if n < len {
            let bytes: Vec<u8> = (0..128).map(|i| 1 + i % 127).collect();
            ensure!(libc::pwrite(fd, bytes.as_ptr().cast(), 128, 0) == 128);
            let mut alias = f.try_clone()?;
            alias.seek(SeekFrom::Start(93))?;
            base.cast::<u8>().write_bytes(0xa6, len);
            ensure!(rc(libc::pread(fd, start.cast(), n + 16, 0) as i64) == expected);
            ensure!(alias.stream_position()? == 93, "pread moved shared offset");
            ensure!(std::slice::from_raw_parts(start, n) == &bytes[..n] && *start.sub(1) == 0xa6);
            start.write_bytes(0xe1, n);
            ensure!(rc(libc::pwrite(fd, start.cast(), n + 16, 0) as i64) == expected);
            ensure!(alias.stream_position()? == 93, "pwrite moved shared offset");
            ensure!(f.metadata()?.len() == 128);
            let mut dst = [0u8; 128];
            ensure!(libc::pread(fd, dst.as_mut_ptr().cast(), 128, 0) == 128);
            ensure!(dst[..n].iter().all(|b| *b == 0xe1) && dst[n..] == bytes[n..]);
        } else {
            base.cast::<u8>().write_bytes(b'X', len);
            for initial in [0, 10] {
                f.set_len(initial)?;
                ok(libc::fallocate(
                    fd,
                    libc::FALLOC_FL_KEEP_SIZE,
                    len as _,
                    len as _,
                ))?;
                ensure!(rc(libc::pwrite(fd, base.cast(), 2 * len, 0) as i64) == expected);
                let m = f.metadata()?;
                ensure!(m.len() == len as u64 && m.blocks() == (len * 2 / 512) as u64);
                let mut dst = vec![0u8; len];
                ensure!(
                    libc::pread(fd, dst.as_mut_ptr().cast(), len, 0) == len as isize
                        && dst.iter().all(|b| *b == b'X')
                );
                f.set_len(0)?;
                ensure!(f.metadata()?.len() == 0 && f.metadata()?.blocks() == 0);
                f.set_len(len as u64)?;
                ensure!(
                    libc::pread(fd, dst.as_mut_ptr().cast(), len, 0) == len as isize
                        && dst.iter().all(|b| *b == 0)
                );
                let before = f.metadata()?.blocks();
                ensure!(
                    rc(libc::pwrite(fd, guard.cast(), len, 0) as i64) == -i64::from(libc::EFAULT)
                );
                if check_hole {
                    let after = f.metadata()?.blocks();
                    let data = rc(libc::lseek(fd, 0, libc::SEEK_DATA));
                    ensure!(
                        after == 0 && data == -i64::from(libc::ENXIO),
                        "initial={initial} blocks={before}->{after}, SEEK_DATA={data}"
                    );
                }
                ensure!(f.metadata()?.len() == len as u64);
                dst.fill(0xff);
                ensure!(
                    libc::pread(fd, dst.as_mut_ptr().cast(), len, 0) == len as isize
                        && dst.iter().all(|b| *b == 0)
                );
            }
        }
    }
    Ok(())
}
