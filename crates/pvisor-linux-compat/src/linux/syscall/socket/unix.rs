// SPDX-License-Identifier: MPL-2.0

use super::*;
use socket2::{Domain, Socket};
use std::{os::unix::net::UnixStream, thread, time::Duration};

pub(super) fn register(s: &mut Suite) {
    s.contract("syscall/bind/unix-dgram-path", Scope::Portable, || {
        use std::os::unix::net::UnixDatagram;

        let dir = tempfile::tempdir_in("/work")?;
        let path = dir.path().join("receiver");
        let receiver = UnixDatagram::bind(&path)?;
        ensure!(UnixDatagram::bind(&path).unwrap_err().raw_os_error() == Some(libc::EADDRINUSE));
        let sender = UnixDatagram::unbound()?;
        ensure!(sender.send_to(b"ping", &path)? == 4);
        let mut bytes = [0; 4];
        receiver.set_nonblocking(true)?;
        ensure!(receiver.recv(&mut bytes)? == 4 && &bytes == b"ping");
        drop(receiver);
        fs::remove_file(&path)?;
        Ok(())
    });
    for (name, kind) in [
        ("stream", SOCK_STREAM),
        ("dgram", SOCK_DGRAM),
        ("seqpacket", SOCK_SEQPACKET),
    ] {
        s.contract(
            format!("syscall/getsockopt/unix-{name}"),
            Scope::Portable,
            move || {
                let socket = Socket::new(Domain::UNIX, kind.into(), None)?;
                ensure!(socket.domain()? == Domain::UNIX && socket.protocol()?.is_none());
                Ok(())
            },
        );
        s.contract(
            format!("syscall/recv/dontwait-{name}"),
            Scope::Portable,
            move || {
                let (a, mut b) = Socket::pair(Domain::UNIX, kind.into(), None)?;
                dontwait(&a)?;
                b.write_all(b"ok")?;
                for flags in [libc::MSG_DONTWAIT | libc::MSG_PEEK, 0] {
                    let mut data = [0u8; 2];
                    ensure!(
                        unsafe { libc::recv(a.as_raw_fd(), data.as_mut_ptr().cast(), 2, flags) }
                            == 2
                            && data == *b"ok"
                    );
                }
                Ok(())
            },
        );
        if kind != SOCK_DGRAM {
            s.contract(
                format!("syscall/recvmsg/rights-peek-{name}"),
                Scope::Portable,
                move || rights_peek(kind),
            );
            s.contract(
                format!("syscall/recvmsg/handoff-{name}"),
                Scope::Portable,
                move || {
                    let (a, b) = Socket::pair(Domain::UNIX, kind.into(), None)?;
                    let (endpoint, mut peer) = UnixStream::pair()?;
                    send(&a, &[endpoint.as_raw_fd()])?;
                    drop(endpoint);
                    let mut received = receive(&b, 0)?;
                    received.write_all(b"ok")?;
                    let mut data = [0; 2];
                    peer.read_exact(&mut data)?;
                    ensure!(data == *b"ok");
                    drop(received);
                    ensure!(peer.read(&mut data)? == 0);
                    Ok(())
                },
            );
            s.contract(
                format!("syscall/sendmsg/rights-cycle-{name}"),
                Scope::Rngk,
                move || {
                    nobody()?;
                    let pair = || Socket::pair(Domain::UNIX, kind.into(), None);
                    let (a, b) = pair()?;
                    let (c, d) = pair()?;
                    let reject = |sender: &Socket, fds: &[i32]| -> Result<()> {
                        ensure!(send(sender, fds).unwrap_err().raw_os_error() == Some(libc::EPERM));
                        Ok(())
                    };
                    reject(&a, &[a.as_raw_fd()])?;
                    reject(&a, &[b.as_raw_fd()])?;
                    reject(&a, &[c.as_raw_fd(), b.as_raw_fd()])?;
                    send(&a, &[c.as_raw_fd()])?;
                    reject(&d, &[b.as_raw_fd()])?;
                    drop(receive(&b, libc::MSG_PEEK)?);
                    reject(&c, &[a.as_raw_fd()])?;
                    drop(receive(&b, 0)?);
                    send(&c, &[a.as_raw_fd()])?;
                    drop(receive(&d, 0)?);
                    Ok(())
                },
            );
        }
    }
    s.contract("syscall/recv/dontwait-udp", Scope::Portable, || {
        dontwait(&UdpSocket::bind("127.0.0.1:0")?)
    });
    s.contract(
        "syscall/recv/dontwait-netlink",
        Scope::Portable,
        || unsafe {
            let s = owned(libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_RAW,
                libc::NETLINK_ROUTE,
            ))?;
            let mut addr: libc::sockaddr_nl = mem::zeroed();
            addr.nl_family = libc::AF_NETLINK as _;
            ok(libc::bind(
                s.as_raw_fd(),
                ptr::from_ref(&addr).cast(),
                size_of_val(&addr) as _,
            ))?;
            dontwait(&s)
        },
    );
    for alias in [true, false] {
        s.contract(
            format!("syscall/poll/duplicate-{alias}"),
            Scope::Portable,
            move || {
                let (reader, mut writer) = UnixStream::pair()?;
                let duplicate = reader.try_clone()?;
                let fd = reader.as_raw_fd();
                let mut entries = [
                    libc::pollfd {
                        fd,
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: if alias { duplicate.as_raw_fd() } else { fd },
                        events: 0,
                        revents: 0,
                    },
                ];
                let sender = thread::spawn(move || {
                    thread::sleep(Duration::from_millis(50));
                    writer.write_all(b"x")?;
                    Ok::<_, io::Error>(writer)
                });
                let n = unsafe { libc::poll(entries.as_mut_ptr(), 2, 1000) };
                let _writer = sender.join().unwrap()?;
                ensure!(n == 1 && entries.map(|e| e.revents) == [libc::POLLIN, 0]);
                Ok(())
            },
        );
    }
}

fn rights_peek(kind: i32) -> Result<()> {
    let (sender, receiver) = Socket::pair(Domain::UNIX, kind.into(), None)?;
    let mut original = tempfile::tempfile_in("/tmp")?;
    original.write_all(b"abc")?;
    original.rewind()?;
    send(&sender, &[original.as_raw_fd()])?;
    let peeked = receive(&receiver, libc::MSG_PEEK | libc::MSG_CMSG_CLOEXEC)?;
    ensure!(poll(&receiver, libc::POLLIN, 0)? == libc::POLLIN);
    let received = receive(&receiver, 0)?;
    ensure!(poll(&receiver, libc::POLLIN, 0)? == 0);
    ensure!(peeked.as_raw_fd() != received.as_raw_fd());
    // SAFETY: both descriptors are live and F_GETFD takes no output pointer.
    unsafe {
        ensure!(libc::fcntl(peeked.as_raw_fd(), libc::F_GETFD) == libc::FD_CLOEXEC);
        ensure!(libc::fcntl(received.as_raw_fd(), libc::F_GETFD) == 0);
    }
    ensure!(read_once(&peeked, 1)? == b"a" && original.stream_position()? == 1);
    drop(peeked);
    ensure!(read_once(&original, 1)? == b"b");
    drop(original);
    ensure!(read_once(&received, 2)? == b"c");
    Ok(())
}

fn dontwait(socket: &impl AsRawFd) -> Result<()> {
    let fd = socket.as_raw_fd();
    let mut buf = [0u8; 64];
    unsafe {
        ensure!(ok(libc::fcntl(fd, libc::F_GETFL))? & libc::O_NONBLOCK == 0);
        ensure!(
            rc(libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), libc::MSG_DONTWAIT) as _)
                == -i64::from(libc::EAGAIN)
        );
        ensure!(ok(libc::fcntl(fd, libc::F_GETFL))? & libc::O_NONBLOCK == 0);
    }
    Ok(())
}

fn send(socket: &Socket, fds: &[i32]) -> io::Result<()> {
    let mut buf = [0usize; 3];
    let len = size_of_val(fds) as u32;
    // SAFETY: one SCM_RIGHTS header followed by at most two descriptors.
    unsafe {
        let mut msg: libc::msghdr = mem::zeroed();
        let mut iov = libc::iovec {
            iov_base: c"x".as_ptr().cast_mut().cast(),
            iov_len: 1,
        };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = buf.as_mut_ptr().cast();
        msg.msg_controllen = libc::CMSG_SPACE(len) as _;
        assert!(msg.msg_controllen as usize <= size_of_val(&buf));
        let c = libc::CMSG_FIRSTHDR(&msg);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_RIGHTS;
        (*c).cmsg_len = libc::CMSG_LEN(len) as _;
        ptr::copy_nonoverlapping(fds.as_ptr(), libc::CMSG_DATA(c).cast(), fds.len());
        if ok(libc::sendmsg(socket.as_raw_fd(), &msg, 0) as i32)? != 1 {
            return Err(io::Error::other("short sendmsg"));
        }
    }
    Ok(())
}

fn receive(socket: &Socket, flags: i32) -> Result<File> {
    let mut buf = [0usize; 3];
    let mut byte = 0u8;
    // SAFETY: aligned storage for one control message; validate its length before reading.
    unsafe {
        let mut msg: libc::msghdr = mem::zeroed();
        let mut iov = libc::iovec {
            iov_base: ptr::from_mut(&mut byte).cast(),
            iov_len: 1,
        };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = buf.as_mut_ptr().cast();
        msg.msg_controllen = size_of_val(&buf) as _;
        ensure!(libc::recvmsg(socket.as_raw_fd(), &mut msg, flags) == 1 && byte == b'x');
        let c = libc::CMSG_FIRSTHDR(&msg);
        ensure!(!c.is_null() && msg.msg_flags & libc::MSG_CTRUNC == 0);
        ensure!(
            (*c).cmsg_level == libc::SOL_SOCKET
                && (*c).cmsg_type == libc::SCM_RIGHTS
                && (*c).cmsg_len as usize == libc::CMSG_LEN(4) as usize
        );
        Ok(owned(libc::CMSG_DATA(c).cast::<i32>().read())?)
    }
}
