// SPDX-License-Identifier: MPL-2.0

use super::{support::*, *};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    mem,
    os::{fd::AsRawFd, unix::fs::FileExt},
    ptr,
};

mod exec;
mod fd;
mod files;
mod futex;
mod namespace;
mod openat2;
mod process;
mod socket;
mod vectored;

pub(super) use exec::exec_child;

pub(super) fn register(s: &mut Suite) {
    exec::register(s);
    futex::register(s);
    namespace::register(s);
    fd::register(s);
    files::register(s);
    openat2::register(s);
    process::register(s);
    socket::register(s);
    vectored::register(s);
    for flags in [0, libc::SFD_NONBLOCK | libc::SFD_CLOEXEC] {
        let item = if flags == 0 {
            "plain"
        } else {
            "nonblock-cloexec"
        };
        s.contract(
            format!("syscall/signalfd/update-dup-{item}"),
            Scope::Portable,
            move || signal_mask(flags),
        );
    }
    s.case("syscall/fchown/bad-fd", -libc::EBADF, || {
        Ok(json!(unsafe {
            rc(libc::syscall(libc::SYS_fchown, -1, -1, -1))
        }))
    });
    for (name, flags, expect) in [("unchanged", 0, 0), ("path-fd", libc::O_PATH, -libc::EBADF)] {
        s.case(format!("syscall/fchown/{name}"), expect, move || {
            let dir = scratch()?;
            let path = dir.path().join("file");
            File::create(&path)?;
            let path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())?;
            let f = unsafe { owned(libc::open(path.as_ptr(), flags))? };
            Ok(json!(unsafe {
                rc(libc::syscall(libc::SYS_fchown, f.as_raw_fd(), -1, -1))
            }))
        });
    }
    s.case("syscall/fchownat/empty-path", 0, || {
        let dir = scratch()?;
        let path = std::ffi::CString::new(dir.path().as_os_str().as_encoded_bytes())?;
        let f = unsafe { owned(libc::open(path.as_ptr(), libc::O_PATH))? };
        Ok(json!(unsafe {
            rc(libc::syscall(
                libc::SYS_fchownat,
                f.as_raw_fd(),
                c"".as_ptr(),
                -1,
                -1,
                libc::AT_EMPTY_PATH,
            ))
        }))
    });
    s.case("syscall/fchownat/unlinked", -libc::ENOENT, || {
        let dir = scratch()?;
        let path = dir.path().join("gone");
        File::create(&path)?;
        fs::remove_file(&path)?;
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())?;
        Ok(json!(unsafe {
            rc(libc::syscall(
                libc::SYS_fchownat,
                libc::AT_FDCWD,
                name.as_ptr(),
                -1,
                -1,
                0,
            ))
        }))
    });
    s.contract("syscall/umount2/invalid-flags", Scope::Portable, || {
        let ret = unsafe {
            rc(libc::syscall(
                libc::SYS_umount2,
                c"/nonexistent".as_ptr(),
                0x40000000,
            ))
        };
        ensure!(ret == -i64::from(libc::EINVAL), "umount2={ret}");
        Ok(())
    });
    s.case("syscall/ioctl/fionread-path-fd", [-libc::EBADF, 99], || {
        let f = unsafe { owned(libc::open(c".".as_ptr(), libc::O_PATH))? };
        let mut n = 99i32;
        let r = unsafe { rc(libc::ioctl(f.as_raw_fd(), libc::FIONREAD, &mut n).into()) };
        Ok(json!([r, n]))
    });
    s.case(
        "syscall/ioctl/fionread-dup-truncate",
        [0, 2, -1, -libc::EFAULT],
        || {
            let mut f = tempfile::tempfile_in(scratch()?.path())?;
            f.write_all(b"abc")?;
            let mut copy = f.try_clone()?;
            let end = available(&f)?;
            copy.seek(SeekFrom::Start(1))?;
            let middle = available(&f)?;
            ensure!(f.stream_position()? == 1);
            f.set_len(0)?;
            let truncated = available(&copy)?;
            let invalid = unsafe {
                rc(libc::ioctl(f.as_raw_fd(), libc::FIONREAD, ptr::null_mut::<i32>()).into())
            };
            Ok(json!([end, middle, truncated, invalid as i32]))
        },
    );
    s.case("syscall/ftruncate/append-through-dup", b"\0z", || {
        let f = tempfile::tempfile_in(scratch()?.path())?;
        let mut copy = f.try_clone()?;
        copy.seek(SeekFrom::Start(1))?;
        ok(unsafe { libc::fcntl(copy.as_raw_fd(), libc::F_SETFL, libc::O_APPEND) })?;
        for len in [3, 3, 1] {
            f.set_len(len)?;
        }
        ensure!(copy.stream_position()? == 1);
        ensure!(copy.write(b"z")? == 1);
        let mut buf = [0; 3];
        let n = f.read_at(&mut buf, 0)?;
        Ok(json!(&buf[..n]))
    });
    s.case("syscall/ioctl/fionread-pipe", 1, || {
        let (r, mut w) = io::pipe()?;
        w.write_all(b"z")?;
        Ok(json!(available(&r)?))
    });
    for size in [0, 1, 7, 9, 15, 128] {
        s.case(
            format!("syscall/sched_getaffinity/size-{size}"),
            if size == 128 { 0 } else { -libc::EINVAL },
            move || {
                let mut mask = [u64::MAX; 16];
                let n = unsafe {
                    rc(libc::syscall(
                        libc::SYS_sched_getaffinity,
                        0,
                        size,
                        mask.as_mut_ptr(),
                    ))
                };
                if n < 0 {
                    ensure!(mask == [u64::MAX; 16]);
                    return Ok(json!(n));
                }
                ensure!(n > 0 && n <= size && n % 8 == 0);
                let (cpus, tail) = mask.split_at(n as usize / 8);
                ensure!(cpus.iter().any(|v| *v != 0) && tail.iter().all(|v| *v == u64::MAX));
                Ok(json!(0))
            },
        );
    }
    s.contract(
        "syscall/sched_getaffinity/guest-mask-width",
        Scope::Portable,
        || {
            let mut mask = [u64::MAX; 2];
            ensure!(
                unsafe { libc::syscall(libc::SYS_sched_getaffinity, 0, 16, mask.as_mut_ptr()) }
                    == 8
            );
            ensure!(mask[0] != 0 && mask[1] == u64::MAX);
            Ok(())
        },
    );
}

fn available(f: &impl AsRawFd) -> Result<i32> {
    let mut bytes = 99i32;
    // SAFETY: FIONREAD fills one integer.
    ok(unsafe { libc::ioctl(f.as_raw_fd(), libc::FIONREAD, &mut bytes) })?;
    Ok(bytes)
}

fn signal_mask(flags: i32) -> Result<()> {
    // SAFETY: mask and siginfo storage have the Linux ABI sizes. Signals
    // are blocked and delivered only inside the case process.
    unsafe {
        let mut mask = mem::zeroed();
        ok(libc::sigemptyset(&mut mask))?;
        ok(libc::sigaddset(&mut mask, libc::SIGUSR1))?;
        let mut f = owned(libc::signalfd(-1, &mask, flags))?;
        let alias = owned(libc::dup(f.as_raw_fd()))?;
        ok(libc::sigaddset(&mut mask, libc::SIGUSR2))?;
        let mut saved = mem::zeroed();
        ok(libc::sigprocmask(libc::SIG_BLOCK, &mask, &mut saved))?;
        let fd = alias.as_raw_fd();
        ensure!(libc::signalfd(fd, &mask, flags ^ (libc::SFD_CLOEXEC | libc::SFD_NONBLOCK)) == fd);
        ensure!(
            libc::fcntl(f.as_raw_fd(), libc::F_GETFL) & libc::O_NONBLOCK
                == flags & libc::O_NONBLOCK
        );
        ensure!(
            libc::fcntl(f.as_raw_fd(), libc::F_GETFD) == i32::from(flags & libc::SFD_CLOEXEC != 0)
        );
        ensure!(libc::fcntl(fd, libc::F_GETFD) == 0);
        ensure!(libc::raise(libc::SIGUSR2) == 0);
        let mut info = [0; size_of::<libc::signalfd_siginfo>()];
        ensure!(
            f.read(&mut info)? == info.len()
                && i32::from_ne_bytes(info[..4].try_into()?) == libc::SIGUSR2
        );
        ok(libc::sigprocmask(
            libc::SIG_SETMASK,
            &saved,
            ptr::null_mut(),
        ))?;
    }
    Ok(())
}
