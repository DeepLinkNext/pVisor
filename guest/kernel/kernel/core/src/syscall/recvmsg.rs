// SPDX-License-Identifier: MPL-2.0

use core::time::Duration;

use aster_time::read_monotonic_time;
use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::{
    fs::file::file_table::{RawFileDesc, WithFileTable},
    net::socket::{Socket, util::RecvFlags},
    prelude::*,
    time::timespec_t,
    util::net::{CMmsgHdr, CUserMsgHdr},
};

pub(super) fn sys_recvmsg(
    sockfd: RawFileDesc,
    user_msghdr_ptr: Vaddr,
    flags: i32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let file = ctx
        .thread_local
        .borrow_file_table_mut()
        .read_with(|table| table.get_file(sockfd.try_into()?).cloned())?;
    let socket = file.as_socket_or_err()?;
    let len = recv_one(
        socket,
        user_msghdr_ptr,
        RecvFlags::from_bits_truncate(flags),
        ctx,
    )?;
    Ok(SyscallReturn::Return(len as _))
}

fn recv_one(
    socket: &dyn Socket,
    user_msghdr_ptr: Vaddr,
    flags: RecvFlags,
    ctx: &Context,
) -> Result<usize> {
    let user_space = ctx.user_space();
    let mut c_user_msghdr: CUserMsgHdr = user_space.read_val(user_msghdr_ptr)?;
    let (output, message_header) = {
        let mut io_vec_writer = c_user_msghdr.copy_writer_array_from_user(&user_space)?;
        socket
            .recvmsg(&mut io_vec_writer, flags)
            .map_err(|err| match err.error() {
                // FIXME: `recvmsg` should not be restarted if a timeout has been set on the socket using `setsockopt`.
                Errno::EINTR => Error::new(Errno::ERESTARTSYS),
                _ => err,
            })?
    };

    let addr = message_header.addr();
    c_user_msghdr.msg_namelen = c_user_msghdr.write_socket_addr_to_user(addr)?;

    let control_messages = message_header.control_messages();
    let (control_len, control_flags) =
        c_user_msghdr.write_control_messages_to_user(control_messages, &user_space, flags)?;
    c_user_msghdr.msg_controllen = control_len as _;
    c_user_msghdr.msg_flags =
        (output.flags() | control_flags | (flags & RecvFlags::MSG_CMSG_CLOEXEC))
            .bits()
            .cast_unsigned();

    user_space.write_val(user_msghdr_ptr, &c_user_msghdr)?;

    Ok(output.len())
}

pub(super) fn sys_recvmmsg(
    sockfd: RawFileDesc,
    messages: Vaddr,
    count: u32,
    flags: i32,
    timeout: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let space = ctx.user_space();
    let deadline = if timeout == 0 {
        None
    } else {
        let duration = Duration::try_from(space.read_val::<timespec_t>(timeout)?)?;
        Some(read_monotonic_time().saturating_add(duration))
    };
    // Keep a single open file description even if another thread reuses the fd.
    let file = ctx
        .thread_local
        .borrow_file_table_mut()
        .read_with(|table| table.get_file(sockfd.try_into()?).cloned())?;
    let socket = file.as_socket_or_err()?;
    let mut flags = RecvFlags::from_bits_truncate(flags);
    let wait_one = flags.contains(RecvFlags::MSG_WAITFORONE);
    flags.remove(RecvFlags::MSG_WAITFORONE);
    let mut received = 0;
    for index in 0..count {
        let result = (|| -> Result<()> {
            let addr = messages
                .checked_add(index as usize * size_of::<CMmsgHdr>())
                .ok_or(Errno::EFAULT)?;
            let len_addr = addr
                .checked_add(core::mem::offset_of!(CMmsgHdr, msg_len))
                .ok_or(Errno::EFAULT)?;
            let len = recv_one(socket, addr, flags, ctx)?;
            space.write_val(len_addr, &(len as u32))?;
            Ok(())
        })();
        if let Err(err) = result {
            if received == 0 {
                return Err(err);
            }
            break;
        }
        received += 1;
        if wait_one {
            flags.insert(RecvFlags::MSG_DONTWAIT);
        }
        // Linux samples the deadline between messages, not during recvmsg.
        if deadline.is_some_and(|end| read_monotonic_time() >= end) {
            break;
        }
    }
    if received != 0 {
        if let Some(end) = deadline {
            let remaining = end.saturating_sub(read_monotonic_time());
            space.write_val(timeout, &timespec_t::from(remaining))?;
        }
    }
    Ok(SyscallReturn::Return(received))
}
