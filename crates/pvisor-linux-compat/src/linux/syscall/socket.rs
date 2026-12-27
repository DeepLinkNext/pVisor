// SPDX-License-Identifier: MPL-2.0

use super::*;
use libc::{AF_INET, AF_UNIX, SOCK_DGRAM, SOCK_NONBLOCK, SOCK_SEQPACKET, SOCK_STREAM};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};

mod inet;
mod lifecycle;
mod unix;

pub(super) fn register(s: &mut Suite) {
    inet::register(s);
    lifecycle::register(s);
    unix::register(s);
    for (item, first, second) in [
        ("wildcard-first", Ipv4Addr::UNSPECIFIED, Ipv4Addr::LOCALHOST),
        ("loopback-first", Ipv4Addr::LOCALHOST, Ipv4Addr::UNSPECIFIED),
    ] {
        s.contract(
            format!("syscall/bind/udp-{item}"),
            Scope::Portable,
            move || {
                let socket = UdpSocket::bind((first, 0))?;
                let addr = socket.local_addr()?;
                ensure!(addr.ip() == first && addr.port() != 0);
                let other = udp()?;
                ensure!(bind(&other, second, addr.port()) == -i64::from(libc::EADDRINUSE));
                drop(socket);
                ensure!(bind(&other, second, addr.port()) == 0);
                Ok(())
            },
        );
    }
    s.contract("syscall/bind/udp-reuse-exact", Scope::Portable, || {
        let server = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        let client = udp()?;
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, server.local_addr()?.port()));
        let from = exchange(&client, &server, addr)?;
        ensure!(exchange(&server, &client, from)? == addr);
        let exact = udp()?;
        for s in [&server, &exact] {
            let yes = 1i32;
            ok(unsafe {
                libc::setsockopt(
                    s.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_REUSEADDR,
                    ptr::from_ref(&yes).cast(),
                    size_of_val(&yes) as _,
                )
            })?;
        }
        ensure!(bind(&exact, Ipv4Addr::LOCALHOST, addr.port()) == 0);
        ensure!(exchange(&client, &exact, addr)? == from);
        Ok(())
    });
    for (name, kind, initial, rest) in [
        ("stream", SOCK_STREAM, 7, 6),
        ("datagram", SOCK_DGRAM, 3, 4),
        ("seqpacket", SOCK_SEQPACKET, 7, 4),
    ] {
        s.case(
            format!("syscall/socketpair/{name}-fionread"),
            [0, initial, rest, rest],
            move || {
                let mut pair = [-1; 2];
                // SAFETY: two descriptors on success; each is transferred once.
                let (mut a, b) = unsafe {
                    ok(libc::socketpair(
                        AF_UNIX,
                        kind | SOCK_NONBLOCK,
                        0,
                        pair.as_mut_ptr(),
                    ))?;
                    (owned(pair[0])?, owned(pair[1])?)
                };
                let empty = available(&b)?;
                ensure!(a.write(b"one")? == 3 && a.write(b"two!")? == 4);
                ensure!(
                    unsafe {
                        rc(
                            libc::ioctl(b.as_raw_fd(), libc::FIONREAD, ptr::null_mut::<i32>())
                                .into(),
                        )
                    } == -i64::from(libc::EFAULT)
                );
                let before = available(&b)?;
                ensure!(read_once(&b, 1)? == b"o");
                let after = available(&b)?;
                drop(a);
                Ok(json!([empty, before, after, available(&b)?]))
            },
        );
    }
    for (name, domain, flags, err) in [
        ("bad-family", -1, 0, libc::EAFNOSUPPORT),
        ("bad-flags", AF_INET, 0x40000000, libc::EINVAL),
    ] {
        s.case(format!("syscall/socket/{name}"), -err, move || {
            Ok(json!(unsafe {
                rc(libc::socket(domain, SOCK_STREAM | flags, 0).into())
            }))
        });
    }
    for (name, domain, flags, err) in [
        ("inet", AF_INET, 0, libc::EOPNOTSUPP),
        ("bad-flags", AF_UNIX, 0x40000000, libc::EINVAL),
    ] {
        s.case(format!("syscall/socketpair/{name}"), -err, move || {
            let mut fds = [-1; 2];
            let result = unsafe {
                rc(libc::socketpair(domain, SOCK_STREAM | flags, 0, fds.as_mut_ptr()).into())
            };
            for fd in fds {
                ensure!(
                    unsafe { rc(libc::fcntl(fd, libc::F_GETFD).into()) } == -i64::from(libc::EBADF)
                );
            }
            Ok(json!(result))
        });
    }
    s.case("syscall/connect/bad-fd", -libc::EBADF, || {
        Ok(json!(unsafe {
            rc(libc::connect(-1, ptr::null(), 0).into())
        }))
    });
    s.contract("syscall/listen/implicit-bind", Scope::Portable, || {
        // SAFETY: the address storage matches AF_INET. Only the guest loopback is contacted.
        unsafe {
            let server = owned(libc::socket(AF_INET, SOCK_STREAM, 0))?;
            let fd = server.as_raw_fd();
            ok(libc::listen(fd, 4))?;
            let mut addr: libc::sockaddr_in = mem::zeroed();
            let mut len = size_of_val(&addr) as libc::socklen_t;
            ok(libc::getsockname(
                fd,
                ptr::from_mut(&mut addr).cast(),
                &mut len,
            ))?;
            ensure!(
                len as usize == size_of_val(&addr)
                    && addr.sin_addr.s_addr == 0
                    && addr.sin_port != 0
            );
            ok(libc::listen(fd, 4))?;
            let mut client = std::net::TcpStream::connect((
                std::net::Ipv4Addr::LOCALHOST,
                u16::from_be(addr.sin_port),
            ))?;
            let peer = owned(libc::accept(fd, ptr::null_mut(), ptr::null_mut()))?;
            client.write_all(b"x")?;
            ensure!(read_once(&peer, 1)? == b"x");
        }
        Ok(())
    });
}

fn udp() -> io::Result<UdpSocket> {
    let file = unsafe { owned(libc::socket(AF_INET, SOCK_DGRAM, 0))? };
    Ok(UdpSocket::from(std::os::fd::OwnedFd::from(file)))
}

fn bind(socket: &UdpSocket, ip: Ipv4Addr, port: u16) -> i64 {
    let addr = libc::sockaddr_in {
        sin_family: AF_INET as _,
        sin_port: port.to_be(),
        sin_addr: libc::in_addr {
            s_addr: u32::from_ne_bytes(ip.octets()),
        },
        sin_zero: [0; 8],
    };
    // SAFETY: bind receives the complete IPv4 address.
    unsafe {
        rc(libc::bind(
            socket.as_raw_fd(),
            ptr::from_ref(&addr).cast(),
            size_of_val(&addr) as _,
        )
        .into())
    }
}

fn exchange(sender: &UdpSocket, receiver: &UdpSocket, to: SocketAddr) -> Result<SocketAddr> {
    ensure!(sender.send_to(b"x", to)? == 1);
    ensure!(poll(receiver, libc::POLLIN, 2000)? & libc::POLLIN != 0);
    receiver.set_nonblocking(true)?;
    let mut data = [0; 1];
    let (len, from) = receiver.recv_from(&mut data)?;
    ensure!(len == 1 && data == *b"x" && from.ip() == Ipv4Addr::LOCALHOST);
    Ok(from)
}
