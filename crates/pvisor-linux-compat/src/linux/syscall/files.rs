// SPDX-License-Identifier: MPL-2.0

use super::*;
use std::os::unix::fs::OpenOptionsExt;

pub(super) fn register(s: &mut Suite) {
    s.contract("syscall/pipe2/nonblock-capacity", Scope::Portable, pipe);
    s.contract("syscall/pipe2/last-writer", Scope::Portable, last_writer);
    s.contract(
        "syscall/pipe2/reopen-as-owner",
        Scope::Portable,
        reopen_pipe,
    );
    s.contract("syscall/lseek/sparse-extents", Scope::Portable, sparse);
    s.contract(
        "syscall/recvmmsg/batch-timeout-truncate",
        Scope::Portable,
        batch,
    );
    for (name, dir) in [("shm", "/dev/shm"), ("tmp", "/tmp")] {
        s.contract(
            format!("syscall/pwritev2/{name}-offsets"),
            Scope::Portable,
            move || positions(dir),
        );
        s.contract(
            format!("syscall/pwritev2/{name}-concurrent"),
            Scope::Portable,
            move || concurrent(dir),
        );
        s.contract(
            format!("syscall/copy_file_range/{name}-offsets-and-links"),
            Scope::Portable,
            move || copy_files(dir),
        );
        s.contract(
            format!("syscall/copy_file_range/{name}-mixed-offsets"),
            Scope::Portable,
            move || mixed_offsets(dir),
        );
    }
    s.contract("syscall/copy_file_range/cross-fs", Scope::Portable, || {
        let mut src = tempfile::tempfile_in("/tmp")?;
        let mut dst = tempfile::tempfile_in("/dev/shm")?;
        src.write_all(b"x")?;
        src.rewind()?;
        ensure!(copy(&src, None, &dst, None, 1, 0) == -i64::from(libc::EXDEV));
        ensure!(src.stream_position()? == 0 && dst.seek(SeekFrom::End(0))? == 0);
        Ok(())
    });
}

fn append(fd: i32, offset: i64) -> i64 {
    let vecs = [c"X", c"Y"].map(|data| libc::iovec {
        iov_base: data.as_ptr().cast_mut().cast(),
        iov_len: 1,
    });
    // SAFETY: both iovecs point at static bytes. Linux pwritev2 has two offset arguments.
    unsafe {
        rc(libc::syscall(
            libc::SYS_pwritev2,
            fd,
            vecs.as_ptr(),
            2,
            offset,
            0,
            libc::RWF_APPEND,
        ))
    }
}

fn pipe() -> Result<()> {
    let mut ends = [-1; 2];
    // SAFETY: pipe2 fills both slots. The syscall error cases use live FDs.
    unsafe {
        ok(libc::pipe2(ends.as_mut_ptr(), libc::O_NONBLOCK))?;
        let [r, w] = ends;
        let size = ok(libc::fcntl(r, libc::F_GETPIPE_SZ))?;
        ensure!(size > 0 && libc::fcntl(w, libc::F_GETPIPE_SZ) == size);
        ensure!(append(w, 0) == -i64::from(libc::ESPIPE));
        ensure!(rc(libc::syscall(libc::SYS_readahead, r, 0, 1)) == -i64::from(libc::EINVAL));
        ensure!(rc(libc::syscall(libc::SYS_readahead, w, 0, 1)) == -i64::from(libc::EBADF));
        ensure!(
            rc(libc::syscall(libc::SYS_sync_file_range, r, 0, 0, 0)) == -i64::from(libc::ESPIPE)
        );
        let mut writer = owned(w)?;
        for _ in (0..size).step_by(4096) {
            ensure!(writer.write(&[0; 4096])? == 4096);
        }
        ensure!(writer.write(b"x").unwrap_err().raw_os_error() == Some(libc::EAGAIN));
        ensure!(libc::fcntl(r, libc::F_GETPIPE_SZ) == size);
        ok(libc::close(r))?;
    }
    Ok(())
}

fn reopen_pipe() -> Result<()> {
    use std::os::unix::fs::MetadataExt;

    let path = |fd: i32| format!("/proc/self/fd/{fd}");
    let (inherited, _writer) = io::pipe()?;
    nobody()?;
    let (reader, mut writer) = io::pipe()?;
    writer.write_all(b"pipe")?;
    let mut reopened = File::open(path(reader.as_raw_fd()))?;
    let metadata = reopened.metadata()?;
    ensure!((metadata.uid(), metadata.gid()) == (65534, 65534));
    let mut bytes = [0; 4];
    reopened.read_exact(&mut bytes)?;
    ensure!(&bytes == b"pipe");
    let error = File::open(path(inherited.as_raw_fd())).unwrap_err();
    ensure!(error.raw_os_error() == Some(libc::EACCES));
    Ok(())
}

fn last_writer() -> Result<()> {
    let mut pair = [-1; 2];
    // SAFETY: pipe2 fills two slots, each transferred once on success.
    let (reader, writer) = unsafe {
        ok(libc::pipe2(pair.as_mut_ptr(), libc::O_NONBLOCK))?;
        (owned(pair[0])?, owned(pair[1])?)
    };
    let mut alias = writer.try_clone()?;
    drop(writer);
    ensure!(poll(&reader, libc::POLLIN, 0)? == 0);
    ensure!(read_once(&reader, 1).unwrap_err().raw_os_error() == Some(libc::EAGAIN));
    alias.write_all(b"end")?;
    drop(alias);
    ensure!(poll(&reader, libc::POLLIN, 0)? == libc::POLLIN | libc::POLLHUP);
    ensure!(read_once(&reader, 4)? == b"end");
    ensure!(poll(&reader, libc::POLLIN, 0)? == libc::POLLHUP);
    ensure!(read_once(&reader, 1)?.is_empty());
    Ok(())
}

fn seek(f: &File, off: i64, whence: i32) -> i64 {
    unsafe { rc(libc::lseek(f.as_raw_fd(), off, whence)) }
}

fn sparse() -> Result<()> {
    let f = tempfile::tempfile_in("/dev/shm")?;
    let p = page() as i64;
    f.set_len(5 * p as u64)?;
    ensure!(seek(&f, 1, libc::SEEK_DATA) == -i64::from(libc::ENXIO));
    ensure!(f.write_at(b"a", p as u64)? == 1 && f.write_at(b"b", 2 * p as u64)? == 1);
    ensure!(seek(&f, 1, libc::SEEK_DATA) == p);
    ensure!(seek(&f, p + 1, libc::SEEK_HOLE) == 3 * p);
    ensure!(seek(&f, 3 * p + 1, libc::SEEK_HOLE) == 3 * p + 1);
    ensure!(seek(&f, 3 * p, libc::SEEK_DATA) == -i64::from(libc::ENXIO));
    Ok(())
}

fn positions(dir: &str) -> Result<()> {
    let mut f = tempfile::tempfile_in(dir)?;
    let mut other = f.try_clone()?;
    ensure!(seek(&f, 0, libc::SEEK_HOLE) == -i64::from(libc::ENXIO));
    f.write_all(b"abcd")?;
    f.seek(SeekFrom::Start(2))?;
    ensure!(append(f.as_raw_fd(), 0) == 2 && other.stream_position()? == 2);
    ensure!(append(other.as_raw_fd(), -1) == 2 && f.stream_position()? == 8);
    ensure!(ok(unsafe { libc::fcntl(f.as_raw_fd(), libc::F_GETFL) })? & libc::O_APPEND == 0);
    ensure!(f.write_at(b"Z", 0)? == 1);
    let mut data = [0; 8];
    ensure!(other.read_at(&mut data, 0)? == 8 && &data == b"ZbcdXYXY");
    f.sync_all()?;
    ensure!(seek(&f, 3, libc::SEEK_DATA) == 3);
    ensure!(seek(&f, 8, libc::SEEK_DATA) == -i64::from(libc::ENXIO));
    ensure!(seek(&other, 9, libc::SEEK_HOLE) == -i64::from(libc::ENXIO));
    ensure!(other.stream_position()? == 3 && seek(&f, 3, libc::SEEK_HOLE) == 8);
    ensure!(
        unsafe { rc(libc::fcntl(f.as_raw_fd(), libc::F_GETPIPE_SZ).into()) }
            == -i64::from(libc::EBADF)
    );
    Ok(())
}

fn concurrent(dir: &str) -> Result<()> {
    let dir = tempfile::tempdir_in(dir)?;
    let path = dir.path().join("append");
    let f = File::create_new(&path)?;
    let mut second = File::options()
        .write(true)
        .custom_flags(libc::O_APPEND)
        .open(&path)?;
    fs::remove_file(path)?;
    let pid = child(|| {
        for _ in 0..64 {
            ensure!(second.write(b"ab")? == 2);
        }
        Ok(())
    })?;
    for _ in 0..64 {
        ensure!(append(f.as_raw_fd(), 0) == 2);
    }
    ensure!(wait(pid, 0)? == 0);
    let data = read_once(&f, 257)?;
    ensure!(data.len() == 256);
    for pair in [b"XY", b"ab"] {
        ensure!(
            data.as_chunks::<2>()
                .0
                .iter()
                .filter(|v| *v == pair)
                .count()
                == 64
        );
    }
    Ok(())
}

fn copy(
    src: &File,
    from: Option<&mut i64>,
    dst: &File,
    to: Option<&mut i64>,
    count: usize,
    flags: u32,
) -> i64 {
    // SAFETY: optional offsets point to independent live off_t values.
    unsafe {
        rc(libc::syscall(
            libc::SYS_copy_file_range,
            src.as_raw_fd(),
            from.map_or(ptr::null_mut(), ptr::from_mut),
            dst.as_raw_fd(),
            to.map_or(ptr::null_mut(), ptr::from_mut),
            count,
            flags,
        ))
    }
}

fn mixed_offsets(dir: &str) -> Result<()> {
    let mut src = tempfile::tempfile_in(dir)?;
    let mut dst = tempfile::tempfile_in(dir)?;
    src.write_all(b"abcdef")?;
    dst.write_all(b"........")?;
    src.seek(SeekFrom::Start(2))?;
    dst.seek(SeekFrom::Start(1))?;
    let mut from = 4;
    ensure!(copy(&src, Some(&mut from), &dst, None, 5, 0) == 2);
    ensure!(from == 6 && src.stream_position()? == 2 && dst.stream_position()? == 3);
    ensure!(copy(&src, Some(&mut from), &dst, None, 1, 0) == 0);
    ensure!(from == 6 && src.stream_position()? == 2 && dst.stream_position()? == 3);

    let mut to = 5;
    ensure!(copy(&src, None, &dst, Some(&mut to), 2, 0) == 2);
    ensure!(to == 7 && src.stream_position()? == 4 && dst.stream_position()? == 3);
    dst.rewind()?;
    ensure!(read_once(&dst, 9)? == b".ef..cd.");
    Ok(())
}

fn copy_files(dir: &str) -> Result<()> {
    let dir = tempfile::tempdir_in(dir)?;
    let path = dir.path().join("src");
    let mut src = File::create_new(&path)?;
    let mut dst = File::create_new(dir.path().join("dst"))?;
    let input: Vec<_> = (0..9001).map(|i| (i * 13) as u8).collect();
    let mut output = [0; 9001];
    src.write_all(&input)?;
    src.seek(SeekFrom::Start(3))?;
    let fd = src.as_raw_fd();
    // SAFETY: these requests only operate on the private file descriptor.
    unsafe {
        ensure!(libc::syscall(libc::SYS_readahead, fd, 0, input.len()) == 0);
        ensure!(libc::syscall(libc::SYS_sync_file_range, fd, 1, 0, 7) == 0);
        for (len, flags) in [(-1i64, 0), (1, 8)] {
            ensure!(
                rc(libc::syscall(libc::SYS_sync_file_range, fd, 0, len, flags))
                    == -i64::from(libc::EINVAL)
            );
        }
    }
    ensure!(src.stream_position()? == 3);
    let (mut from, mut to) = (1, 2);
    ensure!(copy(&src, Some(&mut from), &dst, Some(&mut to), 8200, 0) == 8200);
    ensure!(
        (from, to) == (8201, 8202) && src.stream_position()? == 3 && dst.stream_position()? == 0
    );
    ensure!(dst.read_at(&mut output[..8200], 2)? == 8200 && input[1..8201] == output[..8200]);
    ensure!(copy(&src, None, &dst, None, 9001, 0) == 8998);
    ensure!(src.stream_position()? == 9001 && dst.stream_position()? == 8998);
    ensure!(copy(&src, None, &dst, None, 1, 0) == 0);
    ensure!(dst.read_at(&mut output, 0)? == 8998 && output[..8998] == input[3..]);
    let link = dir.path().join("alias");
    fs::hard_link(path, &link)?;
    let alias = File::options().read(true).write(true).open(link)?;
    (from, to) = (0, 2);
    ensure!(copy(&src, Some(&mut from), &alias, Some(&mut to), 4, 0) == -i64::from(libc::EINVAL));
    ensure!((from, to) == (0, 2));
    to = 8;
    ensure!(copy(&src, Some(&mut from), &alias, Some(&mut to), 3, 0) == 3);
    ensure!(src.read_at(&mut output[..3], 8)? == 3 && output[..3] == input[..3]);
    ensure!(copy(&src, Some(&mut from), &dst, Some(&mut to), 1, 1) == -i64::from(libc::EINVAL));
    ok(unsafe { libc::fcntl(dst.as_raw_fd(), libc::F_SETFL, libc::O_APPEND) })?;
    ensure!(copy(&src, Some(&mut from), &dst, Some(&mut to), 1, 0) == -i64::from(libc::EBADF));
    ensure!((from, to) == (3, 11));
    Ok(())
}

fn batch() -> Result<()> {
    let (a, b) = std::os::unix::net::UnixDatagram::pair()?;
    let fd = b.as_raw_fd();
    // SAFETY: the arrays remain at fixed addresses during recvmmsg. Each
    // message owns one disjoint iovec and the count is at most three.
    unsafe {
        let mut data = [[0u8; 8]; 3];
        let mut iovs: [libc::iovec; 3] = mem::zeroed();
        let mut msgs: [libc::mmsghdr; 3] = mem::zeroed();
        for i in 0..3 {
            iovs[i] = libc::iovec {
                iov_base: data[i].as_mut_ptr().cast(),
                iov_len: 8,
            };
            msgs[i].msg_hdr.msg_iov = &mut iovs[i];
            msgs[i].msg_hdr.msg_iovlen = 1;
            msgs[i].msg_len = 99;
        }
        let ptr = msgs.as_mut_ptr();
        let recv = |fd: i32, n: u32, flags: i32, t: *mut libc::timespec| {
            rc(libc::syscall(libc::SYS_recvmmsg, fd, ptr, n, flags, t))
        };
        let mut t = libc::timespec {
            tv_sec: 0,
            tv_nsec: -1,
        };
        ensure!(recv(-1, 1, libc::MSG_DONTWAIT, &mut t) == -i64::from(libc::EINVAL));
        ensure!(recv(-1, 0, 0, ptr::null_mut()) == -i64::from(libc::EBADF));
        ensure!(libc::syscall(libc::SYS_recvmmsg, fd, 0, 0, 0, 0) == 0);
        ensure!(recv(fd, 2, libc::MSG_DONTWAIT, ptr::null_mut()) == -i64::from(libc::EAGAIN));
        ensure!(a.send(b"a")? == 1 && a.send(b"b\0c")? == 3);
        t = libc::timespec {
            tv_sec: 1,
            tv_nsec: 0,
        };
        ensure!(recv(fd, 3, libc::MSG_WAITFORONE, &mut t) == 2);
        ensure!(t.tv_sec == 0 && t.tv_nsec > 0);
        ensure!(msgs[0].msg_len == 1 && data[0][0] == b'a');
        ensure!(msgs[1].msg_len == 3 && &data[1][..3] == b"b\0c" && msgs[2].msg_len == 99);
        ensure!(a.send(b"abc")? == 3 && a.send(b"d")? == 1);
        (*msgs[0].msg_hdr.msg_iov).iov_len = 2;
        t = mem::zeroed();
        ensure!(recv(fd, 2, libc::MSG_DONTWAIT, &mut t) == 1);
        ensure!(msgs[0].msg_len == 2 && msgs[0].msg_hdr.msg_flags & libc::MSG_TRUNC != 0);
        ensure!(recv(fd, 1, libc::MSG_DONTWAIT, ptr::null_mut()) == 1);
        ensure!(msgs[0].msg_len == 1 && data[0][0] == b'd');
    }
    Ok(())
}
