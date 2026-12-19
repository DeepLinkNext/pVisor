// SPDX-License-Identifier: MPL-2.0

use super::{
    SyscallReturn,
    sched_getattr::{LinuxSchedAttr, access_sched_attr_with},
    sched_setscheduler::SCHED_RESET_ON_FORK,
};
use crate::{prelude::*, thread::Tid};

pub(super) fn sys_sched_getscheduler(tid: Tid, ctx: &Context) -> Result<SyscallReturn> {
    let (policy, reset) = access_sched_attr_with(tid, ctx, |attr| Ok(attr.user_policy()))?;
    let mut policy = LinuxSchedAttr::try_from(policy)?.sched_policy;
    if reset {
        policy |= SCHED_RESET_ON_FORK as u32;
    }
    Ok(SyscallReturn::Return(policy as isize))
}
