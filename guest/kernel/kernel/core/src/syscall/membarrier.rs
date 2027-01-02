// SPDX-License-Identifier: MPL-2.0

use core::sync::atomic::{Ordering, fence};

use ostd::cpu::{CpuSet, num_cpus};

use super::SyscallReturn;
use crate::prelude::*;

const QUERY: u32 = 0;
const PRIVATE_EXPEDITED: u32 = 1 << 3;
const REGISTER_PRIVATE_EXPEDITED: u32 = 1 << 4;

pub(super) fn sys_membarrier(
    cmd: u32,
    flags: u32,
    _cpu_id: i32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    if flags != 0 {
        return_errno!(Errno::EINVAL);
    }
    let user = ctx.user_space();
    let registered = &user.vmar().process_vm().private_expedited;
    match cmd {
        QUERY => {
            return Ok(SyscallReturn::Return(
                (PRIVATE_EXPEDITED | REGISTER_PRIVATE_EXPEDITED) as isize,
            ));
        }
        REGISTER_PRIVATE_EXPEDITED => registered.store(true, Ordering::Release),
        PRIVATE_EXPEDITED => {
            if !registered.load(Ordering::Acquire) {
                return_errno!(Errno::EPERM);
            }
            // Cover migrating threads without sampling a changing affinity mask.
            fence(Ordering::SeqCst);
            if num_cpus() > 1 {
                ostd::smp::inter_processor_call(&CpuSet::new_full(), || fence(Ordering::SeqCst))
                    .wait();
            }
            fence(Ordering::SeqCst);
        }
        _ => return_errno!(Errno::EINVAL),
    }
    Ok(SyscallReturn::Return(0))
}
