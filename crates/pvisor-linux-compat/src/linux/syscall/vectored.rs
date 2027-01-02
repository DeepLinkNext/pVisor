// SPDX-License-Identifier: MPL-2.0

use super::*;
use std::{
    io::{IoSlice, IoSliceMut},
    os::unix::fs::MetadataExt,
    sync::atomic::AtomicU32,
};

pub(super) fn register(s: &mut Suite) {
    for (name, kind) in [
        ("udp", 0),
        ("unix-dgram", libc::SOCK_DGRAM),
        ("unix-seqpacket", libc::SOCK_SEQPACKET),
    ] {
        s.contract(
            format!("syscall/readv/{name}-records"),
            Scope::Portable,
            move || records(kind),
        );
    }
    s.contract("syscall/writev/pipe-resize-atomic", Scope::Portable, pipes);
    s.contract("syscall/readv/eventfd-split", Scope::Portable, counter);
    s.contract("syscall/fallocate/memfd-punch", Scope::Portable, holes);
    s.contract("syscall/fallocate/direct", Scope::Portable, || {
        use std::os::unix::fs::OpenOptionsExt;
        let dir = tempfile::tempdir_in("/dev/shm")?;
        let file = File::options()
            .create_new(true)
            .write(true)
            .custom_flags(libc::O_DIRECT)
            .open(dir.path().join("data"))?;
        // SAFETY: the owned writable file remains open for the syscall.
        ok(unsafe { libc::fallocate(file.as_raw_fd(), 0, 0, 8192) })?;
        ensure!(file.metadata()?.len() == 8192);
        Ok(())
    });
    s.contract("syscall/lseek/truncate-extents", Scope::Portable, extents);
    for (name, path) in [("shm", "/dev/shm"), ("tmp", "/tmp")] {
        s.contract(
            format!("syscall/preadv2/{name}-short-read"),
            Scope::Portable,
            move || short_read(path),
        );
        s.contract(
            format!("syscall/pwritev2/{name}-flags-links"),
            Scope::Portable,
            move || flags(path),
        );
        s.contract(
            format!("syscall/writev/{name}-fsize-signal"),
            Scope::Portable,
            move || limits(path),
        );
    }
}

fn parts() -> [IoSlice<'static>; 2] {
    [IoSlice::new(b"ab"), IoSlice::new(b"CD")]
}

fn records(kind: i32) -> Result<()> {
    let (mut tx, mut rx) = if kind == 0 {
        use std::{net::UdpSocket, os::fd::OwnedFd};
        let receiver = UdpSocket::bind("127.0.0.1:0")?;
        receiver.set_nonblocking(true)?;
        let sender = UdpSocket::bind("127.0.0.1:0")?;
        sender.connect(receiver.local_addr()?)?;
        (
            File::from(OwnedFd::from(sender)),
            File::from(OwnedFd::from(receiver)),
        )
    } else {
        let mut pair = [-1; 2];
        unsafe {
            ok(libc::socketpair(
                libc::AF_UNIX,
                kind | libc::SOCK_NONBLOCK,
                0,
                pair.as_mut_ptr(),
            ))?;
            (owned(pair[0])?, owned(pair[1])?)
        }
    };
    ensure!(tx.write_vectored(&parts())? == 4 && poll(&rx, libc::POLLIN, 1000)? == libc::POLLIN);
    let mut data = [0u8; 8];
    // SAFETY: receive into a fixed buffer and check that only one message was sent.
    unsafe {
        ensure!(
            libc::recv(rx.as_raw_fd(), data.as_mut_ptr().cast(), 8, 0) == 4
                && &data[..4] == b"abCD"
        );
        ensure!(
            rc(libc::recv(rx.as_raw_fd(), data.as_mut_ptr().cast(), 8, 0) as _)
                == -i64::from(libc::EAGAIN)
        );
    }
    for messages in [&[&b"1234"[..]][..], &[&b"12"[..], &b"34"[..]]] {
        for bytes in messages {
            ensure!(
                unsafe { libc::send(tx.as_raw_fd(), bytes.as_ptr().cast(), bytes.len(), 0) }
                    == bytes.len() as isize
            );
        }
        for bytes in messages {
            ensure!(poll(&rx, libc::POLLIN, 1000)? == libc::POLLIN);
            let (a, b) = data[..4].split_at_mut(2);
            let n = rx.read_vectored(&mut [IoSliceMut::new(a), IoSliceMut::new(b)])?;
            ensure!(&data[..n] == *bytes);
        }
    }
    Ok(())
}

fn pipes() -> Result<()> {
    let mut pair = [-1; 2];
    // SAFETY: pipe2 returns two fresh descriptors, duplicated independently.
    unsafe {
        ok(libc::pipe2(pair.as_mut_ptr(), libc::O_NONBLOCK))?;
        let [r, w] = pair;
        let reader = owned(r)?;
        let mut writer = owned(w)?;
        let mut alias = owned(libc::dup(w))?;
        let fd = alias.as_raw_fd();
        ensure!(libc::fcntl(fd, libc::F_SETPIPE_SZ, 4097) == 8192);
        ensure!(libc::fcntl(r, libc::F_GETPIPE_SZ) == 8192);
        for i in 1..=3 {
            ensure!(writer.write(&[i; 4096])? == 4096);
            if i == 1 {
                ensure!(read_once(&reader, 4096)? == [i; 4096]);
            }
        }
        ensure!(rc(libc::fcntl(r, libc::F_SETPIPE_SZ, 4096).into()) == -i64::from(libc::EBUSY));
        ensure!(
            libc::fcntl(fd, libc::F_GETPIPE_SZ) == 8192
                && libc::fcntl(fd, libc::F_SETPIPE_SZ, 16384) == 16384
        );
        for i in 2..=3 {
            ensure!(read_once(&reader, 4096)? == [i; 4096]);
        }
        ensure!(libc::fcntl(fd, libc::F_SETPIPE_SZ, 0) == 4096);
        ensure!(writer.write(&[3; 4094])? == 4094);
        ensure!(alias.write_vectored(&parts()).unwrap_err().raw_os_error() == Some(libc::EAGAIN));
        ensure!(available(&reader)? == 4094 && read_once(&reader, 4096)? == [3; 4094]);
        ensure!(alias.write_vectored(&parts())? == 4 && read_once(&reader, 4096)? == b"abCD");
    }
    Ok(())
}

fn counter() -> Result<()> {
    let mut fd = unsafe { owned(libc::eventfd(7, libc::EFD_NONBLOCK))? };
    let mut data = [0; 8];
    let (a, b) = data.split_at_mut(4);
    let mut dst = [IoSliceMut::new(a), IoSliceMut::new(b)];
    ensure!(fd.read_vectored(&mut dst[..1]).unwrap_err().raw_os_error() == Some(libc::EINVAL));
    ensure!(fd.read_vectored(&mut dst)? == 8 && u64::from_ne_bytes(data) == 7);
    ensure!(fd.read(&mut data).unwrap_err().raw_os_error() == Some(libc::EAGAIN));
    Ok(())
}

fn holes() -> Result<()> {
    // SAFETY: all volatile reads remain within the shared mapping.
    unsafe {
        let mut f = owned(libc::memfd_create(c"holes".as_ptr(), 0))?;
        let fd = f.as_raw_fd();
        for _ in 0..3 {
            ensure!(f.write(&[b'x'; 4096])? == 4096);
        }
        let map = libc::mmap(
            ptr::null_mut(),
            12288,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd,
            0,
        );
        let byte = |i| map.cast::<u8>().add(i).read_volatile();
        ensure!(map != libc::MAP_FAILED && byte(4096) == b'x');
        ok(libc::fallocate(
            fd,
            libc::FALLOC_FL_KEEP_SIZE | libc::FALLOC_FL_PUNCH_HOLE,
            4095,
            4098,
        ))?;
        ensure!(
            libc::lseek(fd, 0, libc::SEEK_HOLE) == 4096
                && libc::lseek(fd, 4096, libc::SEEK_DATA) == 8192
        );
        ensure!([4094, 4095, 4096, 8192, 8193].map(byte) == [b'x', 0, 0, 0, b'x']);
        ok(libc::munmap(map, 12288))?;
    }
    Ok(())
}

fn extents() -> Result<()> {
    let f = File::create_new("/work/extents")?;
    let fd = f.as_raw_fd();
    f.set_len(16384)?;
    ensure!(f.write_at(b"A", 4097)? == 1 && f.write_at(b"B", 8195)? == 1);
    f.sync_all()?;
    unsafe {
        ensure!(
            libc::lseek(fd, 7, libc::SEEK_HOLE) == 7 && libc::lseek(fd, 7, libc::SEEK_DATA) == 4096
        );
        ensure!(
            libc::lseek(fd, 4096, libc::SEEK_HOLE) == 12288
                && libc::lseek(fd, 4099, libc::SEEK_DATA) == 4099
        );
    }
    f.set_len(4096)?;
    f.set_len(16384)?;
    f.sync_all()?;
    ensure!(unsafe { rc(libc::lseek(fd, 0, libc::SEEK_DATA)) } == -i64::from(libc::ENXIO));
    Ok(())
}

fn pwritev2(fd: i32, count: i32, offset: i64, flags: i32) -> i64 {
    let vecs = [c"ab", c"CD"].map(|s| libc::iovec {
        iov_base: s.as_ptr().cast_mut().cast(),
        iov_len: 2,
    });
    // SAFETY: the iovec array and both static strings are live and count <= 2.
    unsafe {
        rc(libc::syscall(
            libc::SYS_pwritev2,
            fd,
            vecs.as_ptr(),
            count,
            offset,
            0,
            flags,
        ))
    }
}

fn short_read(dir: &str) -> Result<()> {
    let mut file = tempfile::tempfile_in(dir)?;
    file.write_all(b"abcdef")?;
    file.seek(SeekFrom::Start(3))?;
    let mut alias = file.try_clone()?;
    for (offset, count, expected, position) in [
        (2i64, 4, b"cdef..", 3),
        (-1, 3, b"def...", 6),
        (-1, 0, b"......", 6),
        (1, 5, b"bcdef.", 6),
    ] {
        let mut bytes = [b'.'; 6];
        let (first, second) = bytes.split_at_mut(2);
        let vectors = [IoSliceMut::new(first), IoSliceMut::new(second)];
        // SAFETY: IoSliceMut is iovec-compatible and borrows disjoint live slices.
        let n = unsafe {
            libc::syscall(
                libc::SYS_preadv2,
                file.as_raw_fd(),
                vectors.as_ptr(),
                vectors.len(),
                offset,
                0,
                0,
            )
        };
        ensure!(
            n == count && &bytes == expected,
            "offset={offset} n={n} bytes={bytes:?}"
        );
        ensure!(alias.stream_position()? == position);
    }
    Ok(())
}

fn flags(dir: &str) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let dir = tempfile::tempdir_in(dir)?;
    env::set_current_dir(dir.path())?;
    let mut f = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_APPEND)
        .open("file")?;
    f.write_all(b"123456")?;
    let ro = File::open("file")?;
    let fd = f.as_raw_fd();
    const NOAPPEND: i32 = 32;
    let mut data = [0u8; 12];
    // SAFETY: positional reads target only the stack buffer. The zero-length
    // writev request does not dereference its vector.
    unsafe {
        let out = libc::iovec {
            iov_base: data.as_mut_ptr().cast(),
            iov_len: data.len(),
        };
        ensure!(rc(libc::writev(ro.as_raw_fd(), ptr::null(), 0) as _) == -i64::from(libc::EBADF));
        ensure!(pwritev2(ro.as_raw_fd(), 0, -1, libc::RWF_APPEND) == -i64::from(libc::EBADF));
        ensure!(pwritev2(-1, 2, 0, 0x8000) == -i64::from(libc::EBADF));
        ensure!(pwritev2(fd, 0, 0, libc::RWF_NOWAIT) == 0);
        ensure!(pwritev2(fd, 2, 0, libc::RWF_NOWAIT) == -i64::from(libc::EOPNOTSUPP));
        ensure!(pwritev2(fd, 2, 0, libc::RWF_APPEND | NOAPPEND) == -i64::from(libc::EINVAL));
        ensure!(
            rc(libc::syscall(
                libc::SYS_preadv2,
                fd,
                &out,
                1,
                0,
                0,
                libc::RWF_NOWAIT
            )) == -i64::from(libc::EOPNOTSUPP)
        );
        ensure!(
            libc::syscall(libc::SYS_preadv2, fd, &out, 1, 0, 0, libc::RWF_APPEND) == 6
                && &data[..6] == b"123456"
        );
        ensure!(pwritev2(fd, 2, 1, NOAPPEND) == 4);
        ensure!(
            f.stream_position()? == 6 && ok(libc::fcntl(fd, libc::F_GETFL))? & libc::O_APPEND != 0
        );
        f.write_all(b"!")?;
        ensure!(ro.read_at(&mut data, 0)? == 7 && &data[..7] == b"1abCD6!");
        fs::create_dir("sub")?;
        for name in [c"other", c"sub/link"] {
            fs::hard_link("file", name.to_str()?)?;
            ensure!(
                rc(libc::syscall(
                    libc::SYS_renameat2,
                    libc::AT_FDCWD,
                    c"file".as_ptr(),
                    libc::AT_FDCWD,
                    name.as_ptr(),
                    libc::RENAME_NOREPLACE
                )) == -i64::from(libc::EEXIST)
            );
        }
    }
    fs::rename("file", "other")?;
    ensure!(fs::metadata("file")?.nlink() == 3);
    Ok(())
}

fn limits(dir: &str) -> Result<()> {
    use std::sync::atomic::Ordering::Relaxed;
    static SIGNALS: AtomicU32 = AtomicU32::new(0);
    extern "C" fn increment(_: i32) {
        SIGNALS.fetch_add(1, Relaxed);
    }
    let mut f = tempfile::tempfile_in(dir)?;
    f.write_all(b"123")?;
    // SAFETY: only this child changes its limits and signal handler. The
    // handler uses a lock-free atomic, not allocation or I/O.
    unsafe {
        ensure!(
            libc::signal(libc::SIGXFSZ, increment as *const () as libc::sighandler_t)
                != libc::SIG_ERR
        );
        let mut lim: libc::rlimit = mem::zeroed();
        ok(libc::getrlimit(libc::RLIMIT_FSIZE, &mut lim))?;
        lim.rlim_cur = 5;
        ok(libc::setrlimit(libc::RLIMIT_FSIZE, &lim))?;
    }
    ensure!(pwritev2(f.as_raw_fd(), 2, 0, libc::RWF_APPEND) == 2 && SIGNALS.load(Relaxed) == 0);
    let mut buf = [0; 8];
    ensure!(f.read_at(&mut buf, 0)? == 5 && &buf[..5] == b"123ab");
    ensure!(f.stream_position()? == 3 && f.write(b"axcd")? == 2 && SIGNALS.load(Relaxed) == 0);
    ensure!(f.stream_position()? == 5);
    ensure!(f.read_at(&mut buf, 0)? == 5 && &buf[..5] == b"123ax");
    ensure!(
        f.write_vectored(&parts()).unwrap_err().raw_os_error() == Some(libc::EFBIG)
            && SIGNALS.load(Relaxed) == 1
    );
    ensure!(
        f.write_at(b"z", 5).unwrap_err().raw_os_error() == Some(libc::EFBIG)
            && SIGNALS.load(Relaxed) == 2
    );
    ensure!(
        f.set_len(6).unwrap_err().raw_os_error() == Some(libc::EFBIG) && SIGNALS.load(Relaxed) == 3
    );
    ensure!(f.write(b"")? == 0 && SIGNALS.load(Relaxed) == 3);
    ensure!(f.stream_position()? == 5 && f.metadata()?.len() == 5);
    ensure!(f.read_at(&mut buf, 0)? == 5 && &buf[..5] == b"123ax");
    f.set_len(4)?;
    ensure!(
        f.seek(SeekFrom::Start(4))? == 4
            && f.write_vectored(&parts())? == 1
            && SIGNALS.load(Relaxed) == 3
    );
    ensure!(f.stream_position()? == 5);
    ensure!(f.read_at(&mut buf, 0)? == 5 && &buf[..5] == b"123aa");
    Ok(())
}
