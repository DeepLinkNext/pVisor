// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::{
    prelude::*,
    process::{Gid, credentials::capabilities::CapSet, posix_thread::ContextPthreadAdminApi},
    security::lsm::hooks as lsm_hooks,
};

pub(super) fn sys_setgroups(
    size: usize,
    group_list_addr: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    debug!("size = {}, group_list_addr = 0x{:x}", size, group_list_addr);

    lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
        ctx.thread_local.borrow_user_ns().as_ref(),
        ctx.posix_thread,
        CapSet::SETGID,
    ))?;

    if size > NGROUPS_MAX {
        return_errno_with_message!(Errno::EINVAL, "size cannot be greater than NGROUPS_MAX");
    }

    let mut groups = vec![Gid::default(); size];
    if size != 0 {
        ctx.user_space()
            .read_bytes(group_list_addr, groups.as_mut_slice().as_mut_bytes())?;
        if groups.contains(&Gid::INVALID) {
            return_errno!(Errno::EINVAL);
        }
    }
    ctx.credentials_mut().set_groups(groups);

    Ok(SyscallReturn::Return(0))
}

const NGROUPS_MAX: usize = 65536;
