// SPDX-License-Identifier: MPL-2.0

use super::*;
use libc::{AF_UNIX, EMFILE, F_GETFD, FD_CLOEXEC, O_CLOEXEC, SOCK_STREAM};

pub(super) fn register(s: &mut Suite) {
    s.contract("syscall/dup2/sparse-limit", Scope::Portable, sparse);
    s.contract(
        "syscall/dup2/preserve-target",
        Scope::Portable,
        preserve_target,
    );
    s.contract(
        "syscall/dup3/shared-description",
        Scope::Portable,
        shared_description,
    );
    s.contract("syscall/setrlimit/nofile-rollback", Scope::Portable, limits);
    for op in ["pipe2", "socketpair", "clone3"] {
        s.contract(
            format!("syscall/{op}/copyout-rollback"),
            Scope::Portable,
            move || rollback(op),
        );
    }
    for (n, slots, cloexec) in [
        (2, 0, false),
        (2, 1, true),
        (2, 2, false),
        (2, 2, true),
        (253, 127, true),
        (253, 253, false),
    ] {
        let mode = if cloexec { "cloexec" } else { "plain" };
        s.contract(
            format!("syscall/recvmsg/rights-{n}-slots-{slots}-{mode}"),
            Scope::Portable,
            move || rights(n, slots, cloexec),
        );
    }
}

fn free_fd(fd: i32) -> Result<i32> {
    // SAFETY: this single-threaded child owns the new descriptor.
    let copy = unsafe { owned(libc::dup(fd))? };
    Ok(copy.as_raw_fd())
}

fn limit(new: i32) -> Result<i32> {
    // SAFETY: only the soft limit of this isolated child is changed.
    unsafe {
        let mut limit: libc::rlimit = mem::zeroed();
        ok(libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit))?;
        let old = limit.rlim_cur;
        limit.rlim_cur = new.try_into()?;
        ok(libc::setrlimit(libc::RLIMIT_NOFILE, &limit))?;
        Ok(old.try_into()?)
    }
}

fn sparse() -> Result<()> {
    let f = File::open("/dev/null")?;
    let fd = f.as_raw_fd();
    let saved = limit(512)?;
    ensure!(saved >= 512);
    let low = free_fd(fd)?;
    // SAFETY: descriptor numbers are reserved in this child only.
    unsafe {
        ensure!(rc(libc::fcntl(fd, libc::F_DUPFD, 512).into()) == -i64::from(libc::EINVAL));
        ensure!(libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 511) == 511);
        ensure!(rc(libc::fcntl(fd, libc::F_DUPFD, 511).into()) == -i64::from(EMFILE));
        ensure!(libc::dup2(fd, 511) == 511 && libc::fcntl(511, F_GETFD) == 0);
        ensure!(libc::dup(fd) == low);
        ok(libc::close(low))?;
        ok(libc::close(511))?;
    }
    ensure!(free_fd(fd)? == low);
    limit(saved)?;
    Ok(())
}

fn preserve_target() -> Result<()> {
    let src = File::open("/dev/null")?;
    let mut target = tempfile::tempfile_in("/tmp")?;
    target.write_all(b"old")?;
    target.seek(SeekFrom::Start(1))?;
    let fd = target.as_raw_fd();
    // SAFETY: both descriptors belong to this case.
    unsafe {
        ok(libc::fcntl(fd, libc::F_SETFD, FD_CLOEXEC))?;
        ensure!(libc::dup2(fd, fd) == fd);
        ensure!(libc::fcntl(fd, F_GETFD) == FD_CLOEXEC);
        ensure!(rc(libc::dup2(-1, fd).into()) == -i64::from(libc::EBADF));
        ensure!(rc(libc::syscall(libc::SYS_dup3, fd, fd, 0)) == -i64::from(libc::EINVAL));
        let result = libc::syscall(libc::SYS_dup3, src.as_raw_fd(), fd, libc::O_NONBLOCK);
        ensure!(rc(result) == -i64::from(libc::EINVAL));
        ensure!(libc::fcntl(fd, F_GETFD) == FD_CLOEXEC);
    }
    ensure!(target.stream_position()? == 1 && read_once(&target, 3)? == b"ld");
    Ok(())
}

fn shared_description() -> Result<()> {
    let dir = scratch()?;
    let path = dir.path().join("data");
    let mut src = File::create_new(&path)?;
    src.write_all(b"abc")?;
    src.seek(SeekFrom::Start(1))?;
    let mut independent = File::open(path)?;
    let target = File::open("/dev/null")?;
    let (from, to) = (src.as_raw_fd(), target.as_raw_fd());
    // SAFETY: replacement is confined to a private live slot in this child.
    unsafe {
        ok(libc::fcntl(from, libc::F_SETFD, 0))?;
        ok(libc::fcntl(to, libc::F_SETFD, 0))?;
        ensure!(libc::syscall(libc::SYS_dup3, from, to, O_CLOEXEC) == i64::from(to));
        ensure!(libc::fcntl(to, F_GETFD) == FD_CLOEXEC && libc::fcntl(from, F_GETFD) == 0);
        ok(libc::fcntl(to, libc::F_SETFL, libc::O_APPEND))?;
        ensure!(ok(libc::fcntl(from, libc::F_GETFL))? & libc::O_APPEND != 0);
        ensure!(ok(libc::fcntl(independent.as_raw_fd(), libc::F_GETFL))? & libc::O_APPEND == 0);
    }
    ensure!(read_once(&target, 1)? == b"b" && src.stream_position()? == 2);
    ensure!(independent.stream_position()? == 0);
    drop(src);
    ensure!(read_once(&target, 2)? == b"c" && read_once(&independent, 3)? == b"abc");
    Ok(())
}

fn limits() -> Result<()> {
    let stable = File::open("/dev/null")?;
    let dir = scratch()?;
    let path = dir.path().join("file");
    let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())?;
    let mut f = File::create_new(&path)?;
    f.write_all(b"x")?;
    let next = free_fd(stable.as_raw_fd())?;
    let saved = limit(next + 1)?;
    let mut pair = [-1; 2];
    // SAFETY: all paths are private to this case; pair has two writable slots.
    unsafe {
        let full = -i64::from(EMFILE);
        ensure!(rc(libc::pipe2(pair.as_mut_ptr(), 0).into()) == full);
        ensure!(rc(libc::socketpair(AF_UNIX, SOCK_STREAM, 0, pair.as_mut_ptr()).into()) == full);
        ensure!(pair == [-1, -1]);
        ensure!(libc::open(c"/dev/null".as_ptr(), 0) == next);
        ensure!(rc(libc::eventfd(0, 0).into()) == full);
        ensure!(rc(libc::socket(AF_UNIX, SOCK_STREAM, 0).into()) == full);
        ensure!(rc(libc::open(name.as_ptr(), libc::O_WRONLY | libc::O_TRUNC).into()) == full);
        let mut b = [0u8];
        ensure!(f.read_at(&mut b, 0)? == 1 && b == *b"x");
        fs::remove_file(&path)?;
        ensure!(
            rc(libc::open(name.as_ptr(), libc::O_WRONLY | libc::O_CREAT, 0o600u32).into()) == full
        );
        ensure!(rc(libc::access(name.as_ptr(), libc::F_OK).into()) == -i64::from(libc::ENOENT));
        limit(next)?;
        ensure!(libc::fcntl(next, F_GETFD) == 0);
        ok(libc::close(next))?;
        ensure!(rc(libc::dup(stable.as_raw_fd()).into()) == full);
    }
    limit(saved)?;
    ensure!(free_fd(stable.as_raw_fd())? == next);
    Ok(())
}

fn rollback(op: &str) -> Result<()> {
    let stable = File::open("/dev/null")?;
    let next = free_fd(stable.as_raw_fd())?;
    let len = page();
    // SAFETY: only the kernel receives the output pointer after mprotect.
    // The child handles only freshly allocated FDs and has no other children.
    unsafe {
        let addr = libc::mmap(
            ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        );
        ensure!(addr != libc::MAP_FAILED);
        let slots = addr.cast::<[i32; 2]>();
        slots.write([-1, -1]);
        ok(libc::mprotect(addr, len, libc::PROT_READ))?;
        let mut pair = [-1i32; 2];
        if op == "clone3" {
            let mut args = [0u64; 11];
            args[0] = libc::CLONE_PIDFD as _;
            args[1] = addr as u64;
            args[4] = libc::SIGCHLD as _;
            let result = rc(libc::syscall(
                libc::SYS_clone3,
                args.as_ptr(),
                size_of_val(&args),
            ));
            if result == 0 {
                libc::_exit(1)
            }
            ensure!(result == -i64::from(libc::EFAULT));
            ensure!(
                rc(libc::waitpid(-1, ptr::null_mut(), libc::WNOHANG).into())
                    == -i64::from(libc::ECHILD)
            );
            args[1] = pair.as_mut_ptr() as u64;
            let pid = libc::syscall(libc::SYS_clone3, args.as_ptr(), size_of_val(&args));
            if pid == 0 {
                libc::_exit(0)
            }
            ensure!(pid > 0 && wait(pid as i32, 0)? == 0);
            ensure!(pair[0] == next && libc::fcntl(next, F_GETFD) == FD_CLOEXEC);
            ok(libc::close(next))?;
        } else {
            let create = |p: *mut i32| {
                if op == "pipe2" {
                    libc::syscall(libc::SYS_pipe2, p, O_CLOEXEC)
                } else {
                    libc::syscall(
                        libc::SYS_socketpair,
                        AF_UNIX,
                        SOCK_STREAM | libc::SOCK_CLOEXEC,
                        0,
                        p,
                    )
                }
            };
            ensure!(rc(create(slots.cast())) == -i64::from(libc::EFAULT));
            ensure!(create(pair.as_mut_ptr()) == 0 && pair[0] == next);
            for fd in pair {
                ensure!(libc::fcntl(fd, F_GETFD) == FD_CLOEXEC);
            }
            let mut writer = owned(pair[1])?;
            let reader = owned(pair[0])?;
            writer.write_all(b"!")?;
            ensure!(read_once(&reader, 1)? == b"!");
        }
        ensure!(slots.read_volatile() == [-1, -1]);
        ok(libc::munmap(addr, len))?;
    }
    Ok(())
}

fn rights(count: usize, slots: usize, cloexec: bool) -> Result<()> {
    use std::os::unix::net::UnixStream;
    let (sender, receiver) = UnixStream::pair()?;
    let file = File::open("/dev/null")?;
    let fd = file.as_raw_fd();
    let bytes = (count * size_of::<i32>()) as u32;
    // SAFETY: aligned storage covers the complete header and payload, and the
    // iovec, file and control buffer stay alive through both calls.
    unsafe {
        let space = libc::CMSG_SPACE(bytes) as usize;
        let mut control = vec![0usize; space.div_ceil(size_of::<usize>())];
        let mut byte = b'a';
        let mut iov = libc::iovec {
            iov_base: ptr::from_mut(&mut byte).cast(),
            iov_len: 1,
        };
        let mut msg: libc::msghdr = mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = space as _;
        let header = libc::CMSG_FIRSTHDR(&msg);
        ensure!(!header.is_null());
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(bytes) as _;
        for i in 0..count {
            libc::CMSG_DATA(header).cast::<i32>().add(i).write(fd);
        }
        ensure!(libc::sendmsg(sender.as_raw_fd(), &msg, 0) == 1);
        let next = free_fd(fd)?;
        let saved = if slots < count {
            Some(limit(next + slots as i32)?)
        } else {
            None
        };
        control.fill(0);
        byte = 0;
        let flags = if cloexec { libc::MSG_CMSG_CLOEXEC } else { 0 };
        ensure!(libc::recvmsg(receiver.as_raw_fd(), &mut msg, flags) == 1 && byte == b'a');
        if let Some(old) = saved {
            limit(old)?;
        }
        ensure!((msg.msg_flags & libc::MSG_CTRUNC != 0) == (slots < count));
        let c = libc::CMSG_FIRSTHDR(&msg);
        if slots == 0 {
            ensure!(c.is_null() && msg.msg_controllen == 0);
        } else {
            ensure!(
                !c.is_null()
                    && (*c).cmsg_level == libc::SOL_SOCKET
                    && (*c).cmsg_type == libc::SCM_RIGHTS
            );
            ensure!((*c).cmsg_len as usize == libc::CMSG_LEN((slots * 4) as _) as usize);
            for i in 0..slots {
                let received = libc::CMSG_DATA(c).cast::<i32>().add(i).read();
                ensure!(libc::fcntl(received, F_GETFD) == if cloexec { FD_CLOEXEC } else { 0 });
                ok(libc::close(received))?;
            }
        }
        ensure!(free_fd(fd)? == next);
    }
    Ok(())
}
