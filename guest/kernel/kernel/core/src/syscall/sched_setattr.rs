// SPDX-License-Identifier: MPL-2.0

use super::{
    SyscallReturn,
    sched_getattr::{access_sched_thread, read_linux_sched_attr_from_user},
    set_priority::nice_limit,
};
use crate::{prelude::*, sched::SchedPolicy, thread::Tid};

pub(super) fn sys_sched_setattr(
    tid: Tid,
    addr: Vaddr,
    flags: u32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    if addr == 0 {
        return_errno_with_message!(Errno::EINVAL, "invalid user space address");
    }
    if flags != 0 {
        // Linux also has no support for any flags yet.
        return_errno_with_message!(Errno::EINVAL, "invalid flags");
    }

    let attr = read_linux_sched_attr_from_user(addr, ctx)?;
    const SCHED_FLAG_RESET_ON_FORK: u64 = 1;
    if attr.sched_flags & !SCHED_FLAG_RESET_ON_FORK != 0 {
        return_errno!(Errno::EINVAL);
    }
    let policy = SchedPolicy::try_from(attr)?;
    apply_policy(
        tid,
        ctx,
        policy,
        attr.sched_flags != 0,
        matches!(policy, SchedPolicy::Fair(_)),
    )?;

    Ok(SyscallReturn::Return(0))
}

pub(super) fn apply_policy(
    tid: Tid,
    ctx: &Context,
    mut policy: SchedPolicy,
    reset: bool,
    change_nice: bool,
) -> Result<()> {
    access_sched_thread(tid, ctx, |thread| {
        let limit = nice_limit(thread, ctx)?;
        thread
            .sched_attr()
            .update_user_policy(|current, reset_on_fork| {
                if !change_nice {
                    policy.set_nice(current.nice());
                }
                if let Some(min) = limit {
                    let leaving_idle = matches!(current, SchedPolicy::UserIdle(_))
                        && !matches!(policy, SchedPolicy::UserIdle(_));
                    if (*reset_on_fork && !reset)
                        || (leaving_idle && i32::from(current.nice().value().get()) < min)
                        || (policy.nice() < current.nice()
                            && i32::from(policy.nice().value().get()) < min)
                    {
                        return_errno!(Errno::EPERM);
                    }
                }
                *current = policy;
                *reset_on_fork = reset;
                Ok(())
            })
    })
}
