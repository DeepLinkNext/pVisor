// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    prelude::*,
    process::{
        ResourceType::RLIMIT_NICE, credentials::capabilities::CapSet, posix_thread::AsPosixThread,
    },
    sched::Nice,
    security::lsm::hooks as lsm_hooks,
    syscall::get_priority::PriorityTarget,
    thread::Thread,
};

/// None means the caller has CAP_SYS_NICE in the target namespace.
pub(super) fn nice_limit(thread: &Thread, ctx: &Context) -> Result<Option<i32>> {
    let target = thread.as_posix_thread().ok_or(Errno::ESRCH)?;
    let process = target.weak_process().upgrade().ok_or(Errno::ESRCH)?;
    if lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
        process.user_ns().lock().as_ref(),
        ctx.posix_thread,
        CapSet::SYS_NICE,
    ))
    .is_ok()
    {
        return Ok(None);
    }
    let euid = ctx.posix_thread.credentials().euid();
    let creds = target.credentials();
    if euid != creds.ruid() && euid != creds.euid() {
        return_errno!(Errno::EPERM);
    }
    let limit = process
        .resource_limits()
        .get_rlimit(RLIMIT_NICE)
        .get_cur()
        .min(40) as i32;
    Ok(Some(20 - limit))
}

pub(super) fn sys_set_priority(
    which: i32,
    who: u32,
    prio: i32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let prio_target = PriorityTarget::new(which, who, ctx)?;
    let new_nice: Nice = {
        let nice_raw = prio.clamp(
            Nice::MIN.value().get() as i32,
            Nice::MAX.value().get() as i32,
        ) as i8;
        nice_raw.try_into().unwrap()
    };

    debug!(
        "set_priority prio_target: {:?}, new_nice: {:?}",
        prio_target, new_nice
    );

    let mut result = Ok(());
    for thread in prio_target.threads()? {
        let update = nice_limit(&thread, ctx).and_then(|limit| {
            thread.sched_attr().update_policy(|policy| {
                if new_nice < policy.nice()
                    && limit.is_some_and(|min| i32::from(new_nice.value().get()) < min)
                {
                    return_errno!(Errno::EACCES);
                }
                policy.set_nice(new_nice);
                Ok(())
            })
        });
        if result.is_ok() {
            result = update;
        }
    }
    result?;

    Ok(SyscallReturn::Return(0))
}
