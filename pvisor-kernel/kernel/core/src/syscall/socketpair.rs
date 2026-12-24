// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::{
    fs::file::{
        FileLike,
        file_table::{FdFlags, FdReservation, FileTableEntry, RawFileDesc},
    },
    net::socket::unix::{UnixDatagramSocket, UnixStreamSocket},
    prelude::*,
    util::net::{CSocketAddrFamily, Protocol, SOCK_TYPE_MASK, SockFlags, SockType},
};

pub(super) fn sys_socketpair(
    domain: i32,
    type_: i32,
    protocol: i32,
    sv: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let domain = CSocketAddrFamily::try_from(domain).map_err(|_| Errno::EAFNOSUPPORT)?;
    let sock_type = SockType::try_from(type_ & SOCK_TYPE_MASK)?;
    let sock_flags = SockFlags::from_bits(type_ & !SOCK_TYPE_MASK).ok_or(Errno::EINVAL)?;
    let protocol = Protocol::try_from(protocol)?;
    debug!(
        "domain = {:?}, sock_type = {:?}, sock_flags = {:?}, protocol = {:?}",
        domain, sock_type, sock_flags, protocol
    );

    macro_rules! file_pair {
        ($expr:expr) => {{
            let (socket_a, socket_b) = $expr;
            (socket_a as Arc<dyn FileLike>, socket_b as Arc<dyn FileLike>)
        }};
    }

    let nonblocking = sock_flags.contains(SockFlags::SOCK_NONBLOCK);
    let (socket_a, socket_b) = match (domain, sock_type) {
        (CSocketAddrFamily::AF_UNIX, SockType::SOCK_STREAM) => {
            file_pair!(UnixStreamSocket::new_pair(nonblocking, sock_type)?)
        }
        (CSocketAddrFamily::AF_UNIX, SockType::SOCK_SEQPACKET) => {
            file_pair!(UnixStreamSocket::new_pair(nonblocking, sock_type)?)
        }
        (CSocketAddrFamily::AF_UNIX, SockType::SOCK_RAW | SockType::SOCK_DGRAM) => {
            file_pair!(UnixDatagramSocket::new_pair(nonblocking))
        }
        (
            CSocketAddrFamily::AF_INET | CSocketAddrFamily::AF_INET6,
            SockType::SOCK_STREAM | SockType::SOCK_DGRAM,
        ) => return_errno!(Errno::EOPNOTSUPP),
        _ => return_errno_with_message!(
            Errno::EAFNOSUPPORT,
            "creating a socket pair for this family is not supported"
        ),
    };

    let fd_flags = if sock_flags.contains(SockFlags::SOCK_CLOEXEC) {
        FdFlags::CLOEXEC
    } else {
        FdFlags::empty()
    };
    let reserved = FdReservation::new(ctx.thread_local.borrow_file_table().unwrap());
    let [fd_a, fd_b] = reserved.fds();
    ctx.user_space()
        .write_val(sv, &SocketFds(fd_a.into(), fd_b.into()))?;
    reserved.install([
        FileTableEntry::new(socket_a, fd_flags),
        FileTableEntry::new(socket_b, fd_flags),
    ]);

    Ok(SyscallReturn::Return(0))
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod)]
struct SocketFds(RawFileDesc, RawFileDesc);
