// SPDX-License-Identifier: MPL-2.0

use super::*;
use socket2::{Domain, Socket, Type};
use std::net::{Shutdown, TcpListener, TcpStream};

pub(super) fn register(s: &mut Suite) {
    for (name, domain) in [("tcp", Domain::IPV4), ("unix", Domain::UNIX)] {
        for (direction, how) in [("read", Shutdown::Read), ("write", Shutdown::Write)] {
            s.contract(
                format!("syscall/shutdown/{name}-{direction}"),
                Scope::Portable,
                move || half_close(domain, how),
            );
        }
        s.contract(
            format!("syscall/close/{name}-last-alias"),
            Scope::Portable,
            move || last_alias(domain),
        );
    }
    for (name, kind) in [
        ("udp", None),
        ("unix-dgram", Some(Type::DGRAM)),
        ("unix-seqpacket", Some(SOCK_SEQPACKET.into())),
    ] {
        s.contract(
            format!("syscall/recvmsg/{name}-truncate"),
            Scope::Portable,
            move || truncate_record(kind),
        );
    }
    s.contract("syscall/recv/udp-empty", Scope::Portable, empty_datagram);
    s.contract("syscall/epoll_ctl/oneshot-rearm", Scope::Portable, oneshot);
}

fn streams(domain: Domain) -> io::Result<(Socket, Socket)> {
    if domain == Domain::UNIX {
        return Socket::pair(domain, Type::STREAM, None);
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let client = TcpStream::connect(listener.local_addr()?)?;
    Ok((client.into(), listener.accept()?.0.into()))
}

fn eof(mut socket: &Socket) -> Result<()> {
    let events = poll(socket, libc::POLLRDHUP, 2000)?;
    ensure!(events & libc::POLLRDHUP != 0, "EOF events={events:#x}");
    for _ in 0..2 {
        ensure!(socket.read(&mut [0])? == 0);
    }
    Ok(())
}

fn half_close(domain: Domain, how: Shutdown) -> Result<()> {
    let (mut client, mut peer) = streams(domain)?;
    let alias = client.try_clone()?;
    if how == Shutdown::Write {
        client.write_all(b"abc")?;
        alias.shutdown(how)?;
        let err = client
            .send_with_flags(b"x", libc::MSG_NOSIGNAL)
            .unwrap_err();
        ensure!(err.raw_os_error() == Some(libc::EPIPE), "send: {err}");
        let mut data = [0; 3];
        peer.read_exact(&mut data)?;
        ensure!(&data == b"abc");
        eof(&peer)?;
        peer.write_all(b"ok")?;
        client.read_exact(&mut data[..2])?;
        ensure!(&data[..2] == b"ok");
    } else {
        alias.shutdown(how)?;
        eof(&client)?;
        client.write_all(b"ok")?;
        let mut data = [0; 2];
        peer.read_exact(&mut data)?;
        ensure!(&data == b"ok");
    }
    Ok(())
}

fn last_alias(domain: Domain) -> Result<()> {
    let (client, mut peer) = streams(domain)?;
    let mut alias = client.try_clone()?;
    drop(client);
    peer.set_nonblocking(true)?;
    let mut data = [0; 3];
    ensure!(peer.read(&mut data).unwrap_err().raw_os_error() == Some(libc::EAGAIN));
    peer.set_nonblocking(false)?;
    alias.write_all(b"end")?;
    drop(alias);
    peer.read_exact(&mut data)?;
    ensure!(&data == b"end");
    eof(&peer)
}

fn udp_pair() -> io::Result<(UdpSocket, UdpSocket)> {
    let rx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    let tx = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    tx.connect(rx.local_addr()?)?;
    Ok((tx, rx))
}

fn empty_datagram() -> Result<()> {
    let (tx, rx) = udp_pair()?;
    rx.set_nonblocking(true)?;
    ensure!(tx.send(b"")? == 0);
    ensure!(poll(&rx, libc::POLLIN, 2000)? == libc::POLLIN);
    let mut data = [0xa5; 4];
    ensure!(rx.peek(&mut data)? == 0 && data == [0xa5; 4]);
    ensure!(poll(&rx, libc::POLLIN, 0)? == libc::POLLIN);
    let (n, from) = rx.recv_from(&mut data)?;
    ensure!(n == 0 && from == tx.local_addr()? && data == [0xa5; 4]);
    ensure!(rx.recv(&mut data).unwrap_err().raw_os_error() == Some(libc::EAGAIN));
    ensure!(tx.send(b"next")? == 4);
    ensure!(poll(&rx, libc::POLLIN, 2000)? == libc::POLLIN);
    ensure!(rx.recv(&mut data)? == 4 && &data == b"next");
    Ok(())
}

fn truncate_record(kind: Option<Type>) -> Result<()> {
    let (tx, rx) = match kind {
        Some(kind) => Socket::pair(Domain::UNIX, kind, None)?,
        None => {
            let (tx, rx) = udp_pair()?;
            (tx.into(), rx.into())
        }
    };
    for record in [b"abcde".as_slice(), b"12345", b"ok"] {
        ensure!(tx.send(record)? == record.len());
    }
    for (flags, count, bytes, truncated) in [
        (libc::MSG_PEEK | libc::MSG_TRUNC, 5, b"ab", true),
        (0, 2, b"ab", true),
        (libc::MSG_TRUNC, 5, b"12", true),
        (0, 2, b"ok", false),
    ] {
        ensure!(poll(&rx, libc::POLLIN, 2000)? == libc::POLLIN);
        let mut data = [0xa5u8; 3];
        let mut iov = libc::iovec {
            iov_base: data.as_mut_ptr().cast(),
            iov_len: 2,
        };
        // SAFETY: only the first two bytes are writable through the iovec.
        // MSG_TRUNC can return a length greater than this buffer.
        let mut msg: libc::msghdr = unsafe { mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        let n = unsafe { libc::recvmsg(rx.as_raw_fd(), &mut msg, flags | libc::MSG_DONTWAIT) };
        ensure!(n == count, "flags={flags:#x} expected={count} recvmsg={n}");
        ensure!((msg.msg_flags & libc::MSG_TRUNC != 0) == truncated);
        ensure!(&data[..2] == bytes && data[2] == 0xa5);
    }
    ensure!(poll(&rx, libc::POLLIN, 0)? == 0);
    Ok(())
}

fn oneshot() -> Result<()> {
    let (mut writer, mut reader) = streams(Domain::UNIX)?;
    let fd = reader.as_raw_fd();
    // SAFETY: the epoll descriptor is owned once and each call borrows one live event.
    unsafe {
        let ep = owned(libc::epoll_create1(libc::EPOLL_CLOEXEC))?;
        let arm = |op, token| {
            let mut event = libc::epoll_event {
                events: (libc::EPOLLIN | libc::EPOLLONESHOT) as u32,
                u64: token,
            };
            ok(libc::epoll_ctl(ep.as_raw_fd(), op, fd, &mut event))
        };
        let next = |ms| -> Result<Option<u64>> {
            let mut event = mem::zeroed();
            if ok(libc::epoll_wait(ep.as_raw_fd(), &mut event, 1, ms))? == 0 {
                return Ok(None);
            }
            ensure!(event.events & libc::EPOLLIN as u32 != 0);
            Ok(Some(event.u64))
        };
        arm(libc::EPOLL_CTL_ADD, 11)?;
        writer.write_all(b"x")?;
        ensure!(next(2000)? == Some(11) && next(0)?.is_none());
        arm(libc::EPOLL_CTL_MOD, 22)?;
        ensure!(next(2000)? == Some(22) && next(0)?.is_none());
        let mut byte = [0];
        reader.read_exact(&mut byte)?;
        ensure!(byte == *b"x");
        arm(libc::EPOLL_CTL_MOD, 33)?;
        ensure!(next(0)?.is_none());
        writer.write_all(b"y")?;
        ensure!(next(2000)? == Some(33));
        reader.read_exact(&mut byte)?;
        ensure!(byte == *b"y");
    }
    Ok(())
}
