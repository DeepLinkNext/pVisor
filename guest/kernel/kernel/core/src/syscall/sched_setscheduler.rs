// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::{SyscallReturn, sched_getattr::LinuxSchedAttr, sched_setattr::apply_policy};
use crate::{prelude::*, thread::Tid};

pub(super) const SCHED_RESET_ON_FORK: i32 = 0x40000000;

pub(super) fn sys_sched_setscheduler(
    tid: Tid,
    policy: i32,
    addr: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    if addr == 0 {
        return_errno_with_message!(Errno::EINVAL, "invalid user space address");
    }

    let prio = ctx.user_space().read_val(addr)?;

    let attr = LinuxSchedAttr {
        sched_policy: (policy & !SCHED_RESET_ON_FORK) as u32,
        sched_priority: prio,
        ..Default::default()
    };

    apply_policy(
        tid,
        ctx,
        attr.try_into()?,
        policy & SCHED_RESET_ON_FORK != 0,
        false,
    )?;

    Ok(SyscallReturn::Return(0))
}
