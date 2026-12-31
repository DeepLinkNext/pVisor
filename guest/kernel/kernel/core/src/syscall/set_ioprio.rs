// SPDX-License-Identifier: MPL-2.0

use core::sync::atomic::Ordering;

use super::{
    SyscallReturn,
    get_ioprio::{
        BE, CLASS_SHIFT, IDLE, KERNEL_IO_PRIORITY, RT, includes_kernel_workers, io_target,
    },
    get_priority::PriorityTarget,
};
use crate::{
    prelude::*,
    process::{Uid, UserNamespace, credentials::capabilities::CapSet, posix_thread::AsPosixThread},
    security::lsm::hooks as lsm_hooks,
};

fn capable(ctx: &Context, cap: CapSet) -> bool {
    lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
        UserNamespace::get_init_singleton(),
        ctx.posix_thread,
        cap,
    ))
    .is_ok()
}

pub(super) fn sys_ioprio_set(
    which: u32,
    who: u32,
    ioprio: u32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let priority = ioprio as u16;
    match priority >> CLASS_SHIFT {
        RT if !capable(ctx, CapSet::SYS_ADMIN) && !capable(ctx, CapSet::SYS_NICE) => {
            return_errno!(Errno::EPERM);
        }
        RT | BE | IDLE => {}
        // Only the low three bits encode the level. Bits 3..12 carry hints.
        0 if priority & 7 == 0 => {}
        _ => return_errno!(Errno::EINVAL),
    }

    // Linux 6.12 selects the literal UID on set, even when who is zero.
    let target = if which == 3 {
        PriorityTarget::User(Uid::new(who))
    } else {
        io_target(which, who, ctx)?
    };
    let kernel_workers = includes_kernel_workers(&target);
    let caller = ctx.posix_thread.credentials();
    for thread in target.threads()? {
        let posix = thread.as_posix_thread().ok_or(Errno::ESRCH)?;
        let uid = posix.credentials().ruid();
        if uid != caller.euid() && uid != caller.ruid() && !capable(ctx, CapSet::SYS_NICE) {
            return_errno!(Errno::EPERM);
        }
        posix.set_io_priority(priority);
    }
    if kernel_workers {
        KERNEL_IO_PRIORITY.store(priority, Ordering::Relaxed);
    }
    Ok(SyscallReturn::Return(0))
}
