// SPDX-License-Identifier: MPL-2.0

use super::*;
use socket2::{Domain, SockAddr, Socket, Type};
use std::net::{IpAddr, Ipv6Addr, TcpStream};

const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;
const ANY: Ipv4Addr = Ipv4Addr::UNSPECIFIED;

fn address(ip: impl Into<IpAddr>, port: u16) -> SockAddr {
    SocketAddr::new(ip.into(), port).into()
}
fn local(s: &Socket) -> Result<SocketAddr> {
    s.local_addr()?.as_socket().context("expected IP address")
}
fn tcp(ip: Ipv4Addr, port: u16, reuse: bool) -> io::Result<Socket> {
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None)?;
    if reuse {
        socket.set_reuse_address(true)?;
    }
    socket.bind(&address(ip, port))?;
    Ok(socket)
}
fn exchange(client: &Socket, peer: &Socket, req: &[u8], reply: &[u8]) -> Result<()> {
    for (mut from, to, data) in [(client, peer, req), (peer, client, reply)] {
        from.write_all(data)?;
        expect_bytes(to, data)?;
    }
    Ok(())
}

fn expect_bytes(peer: &Socket, expected: &[u8]) -> Result<()> {
    let mut bytes = vec![0; expected.len()];
    // SAFETY: bytes is writable for the requested length.
    let received = unsafe {
        libc::recv(
            peer.as_raw_fd(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            libc::MSG_WAITALL,
        )
    };
    ensure!(
        received == expected.len() as isize && bytes == expected,
        "recv returned {received}, data={bytes:?}, expected={expected:?}"
    );
    Ok(())
}

pub(super) fn register(s: &mut Suite) {
    for (label, first, second) in [("wildcard", ANY, LOCAL), ("loopback", LOCAL, ANY)] {
        s.contract(
            format!("syscall/bind/tcp-{label}-first"),
            Scope::Portable,
            move || {
                let a = tcp(first, 0, false)?;
                let addr = address(second, local(&a)?.port());
                let b = Socket::new(Domain::IPV4, Type::STREAM, None)?;
                ensure!(b.bind(&addr).unwrap_err().raw_os_error() == Some(libc::EADDRINUSE));
                drop(a);
                b.bind(&addr)?;
                Ok(())
            },
        );
        s.contract(
            format!("syscall/listen/conflict-{label}"),
            Scope::Portable,
            move || {
                let a = tcp(first, 0, true)?;
                let port = local(&a)?.port();
                let b = tcp(second, port, true)?;
                a.listen(4)?;
                ensure!(b.listen(4).unwrap_err().raw_os_error() == Some(libc::EADDRINUSE));
                ensure!(
                    tcp(second, port, true).unwrap_err().raw_os_error() == Some(libc::EADDRINUSE)
                );
                Ok(())
            },
        );
        s.contract(
            format!("syscall/connect/mapped-{label}"),
            Scope::Ipv6,
            move || mapped(first, None),
        );
        s.contract(
            format!("syscall/connect/refused-{label}"),
            Scope::Ipv6,
            move || mapped(LOCAL, Some(first)),
        );
    }
    s.case("syscall/bind/nonlocal", libc::EADDRNOTAVAIL, || {
        Ok(json!(
            tcp(Ipv4Addr::new(192, 0, 2, 1), 0, false)
                .unwrap_err()
                .raw_os_error()
        ))
    });
    s.contract(
        "syscall/bind/unprivileged-threshold",
        Scope::Portable,
        || {
            let path = "/proc/sys/net/ipv4/ip_unprivileged_port_start";
            ensure!(fs::read_to_string(path)?.trim() == "1024");
            nobody()?;
            ensure!(fs::write(path, b"0\n").unwrap_err().raw_os_error() == Some(libc::EACCES));
            for kind in [Type::STREAM, Type::DGRAM] {
                let socket = Socket::new(Domain::IPV4, kind, None)?;
                ensure!(
                    socket.bind(&address(ANY, 1023)).unwrap_err().raw_os_error()
                        == Some(libc::EACCES)
                );
                socket.bind(&address(ANY, 1024))?;
            }
            Ok(())
        },
    );
    for (name, kind) in [("tcp", Type::STREAM), ("udp", Type::DGRAM)] {
        s.contract(
            format!("syscall/bind/nonroot-{name}"),
            Scope::Portable,
            move || {
                nobody()?;
                let socket = Socket::new(Domain::IPV4, kind, None)?;
                socket.bind(&address(LOCAL, 0))?;
                ensure!(local(&socket)?.port() >= 1024);
                Ok(())
            },
        );
    }
    s.contract("syscall/listen/wildcard", Scope::Portable, || {
        let server = tcp(ANY, 0, false)?;
        let addr = local(&server)?;
        server.listen(4)?;
        ensure!(addr.port() > 0 && local(&server)? == addr && addr.ip() == ANY);
        for _ in 0..2 {
            let client = tcp(ANY, 0, false)?;
            let target = address(LOCAL, addr.port());
            client.connect(&target)?;
            let (peer, source) = server.accept()?;
            ensure!(
                local(&peer)? == target.as_socket().unwrap()
                    && Some(local(&client)?) == source.as_socket()
            );
            exchange(&client, &peer, b"request", b"ok")?;
        }
        Ok(())
    });
    for (family, domain, ip, scope) in [
        ("v4", Domain::IPV4, IpAddr::V4(LOCAL), Scope::Portable),
        (
            "mapped",
            Domain::IPV6,
            IpAddr::V6(LOCAL.to_ipv6_mapped()),
            Scope::Ipv6,
        ),
    ] {
        s.contract(
            format!("syscall/ioctl/tcp-fionread-{family}"),
            scope,
            move || {
                let server = tcp(LOCAL, 0, false)?;
                server.listen(1)?;
                ensure!(available(&server).unwrap_err().raw_os_error() == Some(libc::EINVAL));
                let mut client = Socket::new(domain, Type::STREAM, None)?;
                ensure!(available(&client)? == 0);
                client.connect(&address(ip, local(&server)?.port()))?;
                let (mut peer, _) = server.accept()?;
                peer.write_all(b"hello")?;
                let mut first = [0; 1];
                client.read_exact(&mut first)?;
                ensure!(&first == b"h" && available(&client)? == 4);
                expect_bytes(&client, b"ello")?;
                ensure!(available(&client)? == 0);
                Ok(())
            },
        );
    }
    s.contract("syscall/listen/v6-only", Scope::Ipv6, || {
        let v4 = tcp(ANY, 0, false)?;
        let port = local(&v4)?.port();
        v4.listen(2)?;
        let v6 = Socket::new(Domain::IPV6, Type::STREAM, None)?;
        v6.set_only_v6(true)?;
        v6.bind(&address(Ipv6Addr::UNSPECIFIED, port))?;
        v6.listen(2)?;
        ensure!(v6.only_v6()? && local(&v6)?.ip() == Ipv6Addr::UNSPECIFIED);
        ensure!(v6.set_only_v6(false).unwrap_err().raw_os_error() == Some(libc::EINVAL));
        for (ip, server) in [
            (IpAddr::V4(LOCAL), &v4),
            (IpAddr::V6(Ipv6Addr::LOCALHOST), &v6),
        ] {
            let client = TcpStream::connect((ip, port))?;
            ensure!(poll(server, libc::POLLIN, 2000)? & libc::POLLIN != 0);
            ensure!(server.accept()?.1.as_socket() == Some(client.local_addr()?));
        }
        Ok(())
    });
    s.contract(
        "syscall/connect/mapped-preserve-source",
        Scope::Ipv6,
        ipv6_binding,
    );
    s.contract("syscall/bind/reuse-after-close", Scope::Portable, || {
        reuse(false)
    });
    s.contract("syscall/bind/reuse-mapped-after-close", Scope::Ipv6, || {
        reuse(true)
    });
    for enabled in [true, false] {
        s.contract(
            format!("syscall/accept/inherit-reuse-{enabled}"),
            Scope::Portable,
            move || {
                let server = tcp(LOCAL, 0, false)?;
                server.listen(4)?;
                let addr = server.local_addr()?;
                server.set_reuse_address(enabled)?;
                let _client = TcpStream::connect(addr.as_socket().unwrap())?;
                ensure!(poll(&server, libc::POLLIN, 2000)? & libc::POLLIN != 0);
                server.set_reuse_address(!enabled)?;
                let peer = server.accept()?.0;
                ensure!(peer.reuse_address()? == enabled);
                drop(server);
                let replacement = Socket::new(Domain::IPV4, Type::STREAM, None)?;
                replacement.set_reuse_address(true)?;
                if !enabled {
                    ensure!(
                        replacement.bind(&addr).unwrap_err().raw_os_error()
                            == Some(libc::EADDRINUSE)
                    );
                    peer.set_reuse_address(true)?;
                }
                replacement.bind(&addr)?;
                replacement.listen(4)?;
                Ok(())
            },
        );
    }
    s.contract("syscall/write/tcp-empty", Scope::Portable, tcp_empty_write);
    s.contract("syscall/recv/udp-refused", Scope::Portable, refusal);
    s.contract("syscall/sendto/udp-self", Scope::Portable, || {
        let c = UdpSocket::bind((LOCAL, 0))?;
        let closed = UdpSocket::bind((LOCAL, 0))?.local_addr()?;
        c.send_to(b"unconnected", closed)?;
        ensure!(c.take_error()?.is_none());
        c.connect(c.local_addr()?)?;
        c.send(b"self")?;
        let mut buf = [0; 64];
        ensure!(c.recv(&mut buf)? == 4 && &buf[..4] == b"self" && c.take_error()?.is_none());
        Ok(())
    });
    s.contract("syscall/recv/udp-peer-error", Scope::Portable, || {
        let c = UdpSocket::bind((LOCAL, 0))?;
        let server = UdpSocket::bind((LOCAL, 0))?;
        c.connect(server.local_addr()?)?;
        let closed = UdpSocket::bind((LOCAL, 0))?.local_addr()?;
        c.send_to(b"alternate", closed)?;
        ensure!(c.take_error()?.is_none());
        c.connect(closed)?;
        c.send(b"connected")?;
        ensure!(c.recv(&mut [0; 64]).unwrap_err().raw_os_error() == Some(libc::ECONNREFUSED));
        Ok(())
    });
}

fn tcp_empty_write() -> Result<()> {
    use std::io::IoSlice;

    let listener = tcp(LOCAL, 0, false)?;
    listener.listen(1)?;
    let client = Socket::new(Domain::IPV4, Type::STREAM, None)?;
    client.connect(&listener.local_addr()?)?;
    let (peer, _) = listener.accept()?;
    client.set_nonblocking(true)?;
    let fd = client.as_raw_fd();
    let mut event = libc::epoll_event {
        events: libc::EPOLLOUT as u32,
        u64: fd as u64,
    };
    // SAFETY: the new epoll descriptor is owned once and event holds one entry.
    unsafe {
        let ep = owned(libc::epoll_create1(libc::EPOLL_CLOEXEC))?;
        ok(libc::epoll_ctl(
            ep.as_raw_fd(),
            libc::EPOLL_CTL_ADD,
            fd,
            &mut event,
        ))?;
        ensure!(ok(libc::epoll_wait(ep.as_raw_fd(), &mut event, 1, 2000))? == 1);
    }
    let (token, flags) = (event.u64, event.events);
    ensure!(
        token == fd as u64 && flags == libc::EPOLLOUT as u32,
        "fd={token}, events={flags:#x}"
    );

    // Call write directly so a userspace empty-buffer fast path cannot mask EPIPE.
    let empty_write = || unsafe { rc(libc::write(fd, b"".as_ptr().cast(), 0) as _) };
    let written = empty_write();
    ensure!(written == 0, "empty write returned {written}");
    let sent = client.send(b"")?;
    ensure!(sent == 0, "empty send returned {sent}");
    let empty = [IoSlice::new(b""), IoSlice::new(b"")];
    let sent = client.send_vectored(&empty)?;
    ensure!(sent == 0, "empty sendmsg returned {sent}");
    // SAFETY: IoSlice is ABI-compatible with iovec on Unix.
    let written = unsafe { rc(libc::writev(fd, empty.as_ptr().cast(), 2) as _) };
    ensure!(written == 0, "empty writev returned {written}");

    let sent = client.send_vectored(&[IoSlice::new(b""), IoSlice::new(b"ok")])?;
    ensure!(sent == 2, "mixed sendmsg returned {sent}");
    expect_bytes(&peer, b"ok")?;
    client.shutdown(std::net::Shutdown::Write)?;
    let written = empty_write();
    ensure!(
        written == -i64::from(libc::EPIPE),
        "write after shutdown returned {written}"
    );
    Ok(())
}

fn mapped(ip: Ipv4Addr, refused: Option<Ipv4Addr>) -> Result<()> {
    let server = tcp(ip, 0, false)?;
    if refused.is_none() {
        server.listen(4)?;
    }
    let port = local(&server)?.port();
    let client = Socket::new(Domain::IPV6, Type::STREAM, None)?;
    client.set_nonblocking(true)?;
    let target = address(refused.unwrap_or(LOCAL).to_ipv6_mapped(), port);
    ensure!(client.connect(&target).unwrap_err().raw_os_error() == Some(libc::EINPROGRESS));
    ensure!(poll(&client, libc::POLLOUT, 2000)? & libc::POLLOUT != 0);
    if refused.is_some() {
        ensure!(client.take_error()?.and_then(|e| e.raw_os_error()) == Some(libc::ECONNREFUSED));
        ensure!(client.take_error()?.is_none());
        ensure!(client.peer_addr().unwrap_err().raw_os_error() == Some(libc::ENOTCONN));
    } else {
        ensure!(
            client.take_error()?.is_none() && client.peer_addr()?.as_socket() == target.as_socket()
        );
        client.set_nonblocking(false)?;
        let (peer, source) = server.accept()?;
        let source = source.as_socket().context("mapped peer")?;
        ensure!(local(&peer)? == SocketAddr::from((LOCAL, port)) && source.ip() == LOCAL);
        ensure!(local(&client)? == SocketAddr::from((LOCAL.to_ipv6_mapped(), source.port())));
        exchange(&client, &peer, b"x", b"y")?;
    }
    Ok(())
}

fn ipv6_binding() -> Result<()> {
    let client = Socket::new(Domain::IPV6, Type::STREAM, None)?;
    client.bind(&address(Ipv6Addr::LOCALHOST, 0))?;
    let source = local(&client)?;
    let v4 = tcp(LOCAL, 0, false)?;
    v4.listen(4)?;
    let target = address(LOCAL.to_ipv6_mapped(), local(&v4)?.port());
    ensure!(client.connect(&target).unwrap_err().raw_os_error() == Some(libc::ENETUNREACH));
    ensure!(local(&client)? == source && poll(&v4, libc::POLLIN, 0)? == 0);
    let v6 = Socket::new(Domain::IPV6, Type::STREAM, None)?;
    v6.bind(&address(Ipv6Addr::LOCALHOST, 0))?;
    v6.listen(4)?;
    client.connect(&v6.local_addr()?)?;
    ensure!(v6.accept()?.1.as_socket() == Some(source));
    ensure!(client.peer_addr()?.as_socket() == Some(local(&v6)?));
    Ok(())
}

fn reuse(mapped: bool) -> Result<()> {
    let mut port = 0;
    for i in 0..50 {
        let server = tcp(ANY, port, true)?;
        port = local(&server)?.port();
        server.listen(4)?;
        let target = if !mapped || i % 2 == 0 {
            address(LOCAL, port)
        } else {
            address(LOCAL.to_ipv6_mapped(), port)
        };
        let mut client = TcpStream::connect(target.as_socket().unwrap())?;
        let mut peer = server.accept()?.0;
        ensure!(peer.reuse_address()?);
        peer.write_all(b"a")?;
        let mut byte = [0];
        client.read_exact(&mut byte)?;
        ensure!(byte == *b"a");
        if i % 4 < 2 {
            drop(server);
        }
        drop(peer);
        ensure!(client.read(&mut byte)? == 0);
    }
    Ok(())
}

fn refusal() -> Result<()> {
    let c = UdpSocket::bind((LOCAL, 0))?;
    let server = UdpSocket::bind((LOCAL, 0))?;
    c.connect(server.local_addr()?)?;
    c.send(b"delivered")?;
    let mut buf = [0; 64];
    ensure!(server.recv(&mut buf)? == 9 && &buf[..9] == b"delivered" && c.take_error()?.is_none());
    drop(server);
    c.set_nonblocking(true)?;
    let alias = c.try_clone()?;
    for op in ["getsockopt", "recv", "send"] {
        ensure!(c.send(b"query")? == 5 && poll(&c, libc::POLLIN, 1000)? == libc::POLLERR);
        ensure!(poll(&alias, 0, 0)? == libc::POLLERR);
        let e = match op {
            "recv" => c.recv(&mut buf).unwrap_err(),
            "send" => c.send(b"retry").unwrap_err(),
            _ => alias.take_error()?.context("missing pending error")?,
        };
        ensure!(e.raw_os_error() == Some(libc::ECONNREFUSED), "{op}: {e}");
        ensure!(c.take_error()?.is_none() && poll(&c, libc::POLLIN, 0)? == 0);
        ensure!(alias.take_error()?.is_none() && poll(&alias, 0, 0)? == 0);
    }
    let live = UdpSocket::bind((LOCAL, 0))?;
    c.connect(live.local_addr()?)?;
    ensure!(alias.send(b"ok")? == 2);
    ensure!(live.recv(&mut buf)? == 2 && &buf[..2] == b"ok");
    Ok(())
}
