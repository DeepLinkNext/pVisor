// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::{
    SyscallReturn, sched_get_priority_max::rt_to_static, sched_getattr::access_sched_attr_with,
};
use crate::{prelude::*, sched::SchedPolicy, thread::Tid};

pub(super) fn sys_sched_getparam(tid: Tid, addr: Vaddr, ctx: &Context) -> Result<SyscallReturn> {
    if addr == 0 {
        return_errno_with_message!(Errno::EINVAL, "invalid user space address");
    }

    let policy = access_sched_attr_with(tid, ctx, |attr| Ok(attr.policy()))?;
    let rt_prio = match policy {
        SchedPolicy::RealTime { rt_prio, .. } => rt_to_static(rt_prio),
        _ => 0,
    };

    ctx.user_space().write_val(addr, &rt_prio)?;

    Ok(SyscallReturn::Return(0))
}

pub(super) fn sys_sched_rr_get_interval(
    tid: Tid,
    addr: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let policy = access_sched_attr_with(tid, ctx, |attr| Ok(attr.policy()))?;
    let ns = match policy {
        SchedPolicy::RealTime { rt_policy, .. } => rt_policy.interval_ns(),
        _ => 0,
    };
    let interval = crate::time::timespec_t::from(core::time::Duration::from_nanos(ns));
    ctx.user_space().write_val(addr, &interval)?;
    Ok(SyscallReturn::Return(0))
}
