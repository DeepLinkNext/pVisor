// SPDX-License-Identifier: MPL-2.0

use super::{support::*, *};
use std::{
    fs::{File, OpenOptions},
    io::Write,
    os::{
        fd::AsRawFd,
        unix::fs::{FileTypeExt, MetadataExt},
    },
    ptr,
};

pub(super) fn register(s: &mut Suite) {
    for (name, minor) in [
        ("null", 3),
        ("zero", 5),
        ("full", 7),
        ("random", 8),
        ("urandom", 9),
    ] {
        let open = move || File::open(format!("/dev/{name}"));
        s.case(
            format!("devfs/{name}/device-number"),
            [1, minor],
            move || {
                let m = open()?.metadata()?;
                ensure!(m.file_type().is_char_device());
                Ok(json!([libc::major(m.rdev()), libc::minor(m.rdev())]))
            },
        );
        let input = libc::POLLIN | libc::POLLRDNORM;
        let all = input | libc::POLLOUT | libc::POLLWRNORM;
        s.case(
            format!("devfs/{name}/poll"),
            if name == "random" { input } else { all },
            move || Ok(json!(poll(&open()?, all, 0)?)),
        );
        let (prot, flags, errno) = if name == "zero" {
            (libc::PROT_WRITE, libc::MAP_SHARED, libc::EACCES)
        } else {
            (libc::PROT_READ, libc::MAP_PRIVATE, libc::ENODEV)
        };
        s.case(format!("devfs/{name}/mmap-readonly-fd"), errno, move || {
            let f = open()?;
            // SAFETY: the kernel chooses a free address; no mapping is dereferenced.
            let addr =
                unsafe { libc::mmap(ptr::null_mut(), page(), prot, flags, f.as_raw_fd(), 0) };
            ensure!(addr == libc::MAP_FAILED, "unexpected successful mmap");
            Ok(json!(io::Error::last_os_error().raw_os_error()))
        });
        if matches!(name, "null" | "zero" | "full") {
            s.contract(
                format!("devfs/{name}/seek-and-reuse"),
                Scope::Portable,
                move || {
                    use std::io::{Seek, SeekFrom};
                    let mut f = OpenOptions::new()
                        .read(true)
                        .write(true)
                        .open(format!("/dev/{name}"))?;
                    let mut alias = f.try_clone()?;
                    ensure!(f.seek(SeekFrom::Start(123))? == 0);
                    if name == "full" {
                        ensure!(f.write(b"x").unwrap_err().raw_os_error() == Some(libc::ENOSPC));
                    } else {
                        ensure!(f.write(b"x")? == 1);
                    }
                    ensure!(alias.seek(SeekFrom::End(7))? == 0);
                    let bytes = read_once(&alias, 3)?;
                    if name == "null" {
                        ensure!(bytes.is_empty());
                    } else {
                        ensure!(bytes == [0; 3]);
                    }
                    ensure!(f.stream_position()? == 0);
                    Ok(())
                },
            );
            s.case(
                format!("devfs/{name}/read-16"),
                if name == "null" {
                    vec![]
                } else {
                    vec![0u8; 16]
                },
                move || Ok(json!(read_once(&open()?, 16)?)),
            );
            s.case(
                format!("devfs/{name}/write-3"),
                if name == "full" { -libc::ENOSPC } else { 3 },
                move || {
                    let mut f = OpenOptions::new()
                        .write(true)
                        .open(format!("/dev/{name}"))?;
                    Ok(json!(match f.write(b"abc") {
                        Ok(n) => n as i32,
                        Err(e) => -e.raw_os_error().context("write")?,
                    }))
                },
            );
        }
    }
    s.case("devfs/shm/mode", 0o1777, || {
        Ok(json!(fs::metadata("/dev/shm")?.mode() & 0o7777))
    });
    s.contract("devfs/zero/fork-cow-and-shared", Scope::Portable, zero_maps);
}

fn zero_maps() -> Result<()> {
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/zero")?;
    let size = page();
    // SAFETY: mappings are disjoint, live until munmap and accessed only at
    // valid page starts. The EOF fault is confined to a separate child.
    unsafe {
        let map = |flags, offset| -> Result<*mut u8> {
            let p = libc::mmap(
                ptr::null_mut(),
                2 * size,
                libc::PROT_READ | libc::PROT_WRITE,
                flags,
                f.as_raw_fd(),
                offset,
            );
            ensure!(
                p != libc::MAP_FAILED,
                "mmap: {}",
                io::Error::last_os_error()
            );
            Ok(p.cast())
        };
        let private = map(libc::MAP_PRIVATE, 0)?;
        let shared = map(libc::MAP_SHARED, size as _)?;
        let other = map(libc::MAP_SHARED, size as _)?;
        drop(f);
        ensure!(private.read_volatile() == 0 && shared.read_volatile() == 0);
        private.write_volatile(1);
        shared.write_volatile(2);
        let pid = fork()?;
        if pid == 0 {
            if private.read_volatile() != 1 || shared.read_volatile() != 2 {
                libc::_exit(1)
            }
            private.write_volatile(3);
            shared.write_volatile(4);
            libc::_exit(0);
        }
        ensure!(wait(pid, 0)? == 0);
        ensure!(
            private.read_volatile() == 1
                && shared.read_volatile() == 4
                && other.read_volatile() == 0
        );
        let pid = fork()?;
        if pid == 0 {
            libc::_exit(shared.add(size).read_volatile().into())
        }
        let status = wait(pid, 0)?;
        ensure!(
            libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == libc::SIGBUS,
            "wait={status}"
        );
        for p in [private, shared, other] {
            ok(libc::munmap(p.cast(), 2 * size))?;
        }
    }
    Ok(())
}
