// SPDX-License-Identifier: MPL-2.0

use super::*;
use std::{
    io::{Seek, SeekFrom, Write},
    mem,
};

pub(super) fn register(s: &mut Suite) {
    s.contract("tmpfs/getdents64/cursor", Scope::Rngk, cursor);
    s.contract("tmpfs/getdents64/batch-fault", Scope::Rngk, batch);
    s.contract("tmpfs/lookup/negative-cache", Scope::Portable, cached_names);
    s.contract("tmpfs/lookup/replace-open", Scope::Portable, replace_open);
    for len in [1, 7, 127, 128, 129, 255, libc::PATH_MAX as usize] {
        s.contract(
            format!("tmpfs/lookup/guard-{len}"),
            Scope::Portable,
            move || path_copy(len),
        );
    }
}

fn cursor() -> Result<()> {
    let dir = scratch()?;
    let mut f = File::open(dir.path())?;
    let fd = f.as_raw_fd();
    for name in [c"a", c"b", c"c"] {
        // SAFETY: exclusive creation relative to a private directory.
        drop(unsafe {
            owned(libc::openat(
                fd,
                name.as_ptr(),
                libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY,
                0o600u32,
            ))?
        });
    }
    ok(unsafe { libc::unlinkat(fd, c"b".as_ptr(), 0) })?;
    for _ in 0..2 {
        f.rewind()?;
        let mut record = [0u8; 24];
        for name in [c".", c"..", c"a", c"c"] {
            ensure!(dents(fd, &mut record[..16]) == -i64::from(libc::EINVAL));
            ensure!(
                dents(fd, &mut record) == 24 && record[19..].starts_with(name.to_bytes_with_nul())
            );
        }
        ensure!(dents(fd, &mut record) == 0 && dents(fd, &mut record) == 0);
    }
    Ok(())
}

fn dents(fd: i32, buf: &mut [u8]) -> i64 {
    // SAFETY: the writable buffer covers exactly the requested length.
    unsafe {
        rc(libc::syscall(
            libc::SYS_getdents64,
            fd,
            buf.as_mut_ptr(),
            buf.len(),
        ))
    }
}

fn batch() -> Result<()> {
    let dir = scratch()?;
    let mut f = File::open(dir.path())?;
    let fd = f.as_raw_fd();
    let names: Vec<_> = (0..96)
        .map(|i| {
            if i % 2 == 0 {
                format!("f{i:02}")
            } else {
                format!("long-name-{i:02}")
            }
        })
        .collect();
    for name in &names {
        File::create_new(dir.path().join(name))?;
    }
    for i in [2, 37] {
        fs::remove_file(dir.path().join(&names[i]))?;
    }
    ensure!(f.seek(SeekFrom::Start(2))? == 2);
    let mut stream = [0; 4096];
    let len = usize::try_from(dents(fd, &mut stream))?;
    let mut ends = Vec::new();
    let mut pos = 0;
    for (i, name) in names
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != 2 && *i != 37)
    {
        let record = &stream[pos..len];
        ensure!(u64::from_ne_bytes(record[8..16].try_into()?) == i as u64 + 2);
        let size = u16::from_ne_bytes(record[16..18].try_into()?) as usize;
        ensure!(size == (20 + name.len()).next_multiple_of(8) && record[18] == libc::DT_REG);
        ensure!(record[19..].starts_with(name.as_bytes()) && record[19 + name.len()] == 0);
        pos += size;
        ends.push(pos);
    }
    ensure!(pos == len && len < page());
    let alias = f.try_clone()?;
    let mut tail = [0; 4096];
    let limits = [
        0,
        1,
        ends[0] - 1,
        ends[0],
        ends[1] + 1,
        ends[31] - 1,
        ends[31],
        ends[31] + 1,
        ends[64] + 7,
        len - 1,
    ];
    let guard = Guard::new()?;
    for limit in limits {
        let accepted = ends
            .iter()
            .copied()
            .take_while(|n| *n <= limit)
            .last()
            .unwrap_or(0);
        for fault in [false, true] {
            ensure!(f.seek(SeekFrom::Start(2))? == 2);
            let n = if fault {
                // SAFETY: only the kernel accesses the protected suffix.
                unsafe {
                    rc(libc::syscall(
                        libc::SYS_getdents64,
                        fd,
                        guard.end.sub(limit),
                        len,
                    ))
                }
            } else {
                dents(fd, &mut tail[..limit])
            };
            if accepted == 0 {
                ensure!(n == -i64::from(if fault { libc::EFAULT } else { libc::EINVAL }));
            } else {
                ensure!(n == accepted as i64);
                let prefix = if fault {
                    // SAFETY: accepted <= limit, within the writable prefix.
                    unsafe { std::slice::from_raw_parts(guard.end.sub(limit), accepted) }
                } else {
                    &tail[..accepted]
                };
                ensure!(prefix == &stream[..accepted]);
            }
            ensure!(dents(alias.as_raw_fd(), &mut tail) == (len - accepted) as i64);
            ensure!(tail[..len - accepted] == stream[accepted..len]);
            ensure!(dents(fd, &mut tail) == 0);
        }
    }
    Ok(())
}

fn path_copy(len: usize) -> Result<()> {
    let dir = scratch()?;
    env::set_current_dir(dir.path())?;
    let guard = Guard::new()?;
    ensure!(page() >= libc::PATH_MAX as usize);
    // SAFETY: two writable pages precede the guard. Only access(2) reads
    // deliberately unterminated strings across this protection boundary.
    unsafe {
        if len == libc::PATH_MAX as usize {
            let path = guard.end.sub(len);
            path.write_bytes(b'/', len);
            ensure!(rc(libc::access(path.cast(), 0).into()) == -i64::from(libc::ENAMETOOLONG));
            *path.add(len - 1) = 0;
            ok(libc::access(path.cast(), 0))?;
        } else {
            let name = guard.end.sub(len + 1);
            name.write_bytes(b'p', len);
            *name.add(len) = 0;
            drop(owned(libc::open(
                name.cast(),
                libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY,
                0o600u32,
            ))?);
            let cross = guard.end.sub(page() + 1);
            ptr::copy_nonoverlapping(name, cross, len + 1);
            ok(libc::access(cross.cast(), 0))?;
            ok(libc::unlink(name.cast()))?;
            ensure!(rc(libc::access(cross.cast(), 0).into()) == -i64::from(libc::ENOENT));
            *name.add(len) = b'p';
            ensure!(rc(libc::access(name.cast(), 0).into()) == -i64::from(libc::EFAULT));
        }
    }
    Ok(())
}

fn replace_open() -> Result<()> {
    let dir = scratch()?;
    let target = dir.path().join("target");
    let incoming = dir.path().join("incoming");
    let old = File::create_new(&target)?;
    old.write_all_at(b"old", 0)?;
    let new = File::create_new(&incoming)?;
    new.write_all_at(b"new", 0)?;
    fs::rename(&incoming, &target)?;
    ensure!(!incoming.try_exists()? && fs::metadata(&target)?.ino() == new.metadata()?.ino());
    ensure!(old.metadata()?.nlink() == 0 && new.metadata()?.nlink() == 1);
    let mut bytes = [0; 3];
    old.read_exact_at(&mut bytes, 0)?;
    ensure!(&bytes == b"old");
    old.write_all_at(b"OLD", 0)?;
    old.read_exact_at(&mut bytes, 0)?;
    ensure!(&bytes == b"OLD" && fs::read(&target)? == b"new");
    new.write_all_at(b"NEW", 0)?;
    ensure!(fs::read(&target)? == b"NEW");
    Ok(())
}

fn cached_names() -> Result<()> {
    let dir = scratch()?;
    env::set_current_dir(dir.path())?;
    fs::create_dir("pack")?;
    fs::create_dir("other")?;
    let pack = File::open("pack")?;
    let fd = pack.as_raw_fd();
    let (a, b, c) = (c"pack-id.keep", c"pack-id.promisor", c"pack-id.mtimes");
    let missing = |name: &CStr| -> Result<()> {
        ensure!(
            unsafe { rc(libc::faccessat(fd, name.as_ptr(), 0, 0).into()) }
                == -i64::from(libc::ENOENT)
        );
        Ok(())
    };
    // SAFETY: all paths stay inside the fixture; each stat buffer is writable.
    unsafe {
        let mut st: libc::stat = mem::zeroed();
        for name in [a, b, c] {
            missing(name)?;
            ensure!(
                rc(libc::fstatat(fd, name.as_ptr(), &mut st, 0).into()) == -i64::from(libc::ENOENT)
            );
        }
        let pid = child(|| {
            let mut f = owned(libc::openat(
                fd,
                a.as_ptr(),
                libc::O_CREAT | libc::O_EXCL | libc::O_RDWR,
                0o600u32,
            ))?;
            f.write_all(b"x")?;
            Ok(())
        })?;
        ensure!(wait(pid, 0)? == 0);
        ok(libc::fstatat(fd, a.as_ptr(), &mut st, 0))?;
        ensure!(st.st_size == 1);
        let ino = st.st_ino;
        ok(libc::renameat(fd, a.as_ptr(), fd, b.as_ptr()))?;
        missing(a)?;
        ok(libc::fstatat(fd, b.as_ptr(), &mut st, 0))?;
        ensure!(st.st_ino == ino);
        ok(libc::linkat(fd, b.as_ptr(), fd, c.as_ptr(), 0))?;
        ok(libc::unlinkat(fd, b.as_ptr(), 0))?;
        missing(b)?;
        let dst = c"other/pack-id.mtimes";
        ensure!(rc(libc::access(dst.as_ptr(), 0).into()) == -i64::from(libc::ENOENT));
        ok(libc::renameat(fd, c.as_ptr(), libc::AT_FDCWD, dst.as_ptr()))?;
        missing(c)?;
        ensure!(fs::metadata("other/pack-id.mtimes")?.ino() == ino);
    }
    Ok(())
}
