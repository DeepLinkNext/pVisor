// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::{
    prelude::*,
    process::{
        credentials::capabilities::CapSet,
        pid_table,
        posix_thread::{AsPosixThread, RobustListHead, alien_access::AlienAccessMode},
    },
    security::lsm::hooks as lsm_hooks,
    thread::Tid,
};

pub(super) fn sys_set_robust_list(head: Vaddr, len: usize, ctx: &Context) -> Result<SyscallReturn> {
    if len != size_of::<RobustListHead>() {
        return_errno!(Errno::EINVAL);
    }
    // Userspace updates the list after registration, including the first link.
    ctx.posix_thread.set_robust_head(head);
    Ok(SyscallReturn::Return(0))
}

pub(super) fn sys_get_robust_list(
    tid: Tid,
    head_out: Vaddr,
    len_out: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let head = if tid == 0 || tid == ctx.posix_thread.tid() {
        ctx.posix_thread.robust_head()
    } else {
        let thread = pid_table::pid_table_mut()
            .get_thread(tid)
            .ok_or(Errno::ESRCH)?;
        let target = thread.as_posix_thread().ok_or(Errno::ESRCH)?;
        let process = target.weak_process().upgrade().ok_or(Errno::ESRCH)?;
        let guard = process.lock_vmar();
        target.check_alien_access_from(ctx.posix_thread, AlienAccessMode::READ_WITH_REAL_CREDS)?;
        if !Arc::ptr_eq(&process, &ctx.process)
            && guard.as_ref().is_some_and(|vm| !vm.process_vm().dumpable())
        {
            lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
                process.user_ns().lock().as_ref(),
                ctx.posix_thread,
                CapSet::SYS_PTRACE,
            ))?;
        }
        target.robust_head()
    };
    let space = ctx.user_space();
    space.write_val(len_out, &size_of::<RobustListHead>())?;
    space.write_val(head_out, &head)?;
    Ok(SyscallReturn::Return(0))
}
