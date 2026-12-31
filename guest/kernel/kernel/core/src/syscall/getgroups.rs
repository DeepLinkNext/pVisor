// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::prelude::*;

pub(super) fn sys_getgroups(
    size: i32,
    group_list_addr: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    debug!("size = {}, group_list_addr = 0x{:x}", size, group_list_addr);

    if size < 0 {
        return_errno_with_message!(Errno::EINVAL, "size cannot be negative");
    }

    let credentials = ctx.posix_thread.credentials();
    let groups = credentials.groups();

    if size == 0 {
        return Ok(SyscallReturn::Return(groups.len() as _));
    }

    if groups.len() > size as usize {
        return_errno_with_message!(
            Errno::EINVAL,
            "size is less than the number of supplementary group IDs"
        );
    }

    if !groups.is_empty() {
        ctx.user_space()
            .write_bytes(group_list_addr, groups.as_ref().as_bytes())?;
    }

    Ok(SyscallReturn::Return(groups.len() as _))
}
