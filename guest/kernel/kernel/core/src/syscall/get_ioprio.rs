// SPDX-License-Identifier: MPL-2.0

use core::sync::atomic::{AtomicU16, Ordering};

use super::{SyscallReturn, get_priority::PriorityTarget};
use crate::{prelude::*, process::posix_thread::AsPosixThread, sched::SchedPolicy};

pub(super) const CLASS_SHIFT: u32 = 13;
pub(super) const RT: u16 = 1;
pub(super) const BE: u16 = 2;
pub(super) const IDLE: u16 = 3;

// Linux includes real-time kernel workers in UID 0 queries. RNGK kernel
// threads have no POSIX IDs, so keep their shared I/O priority separately.
pub(super) static KERNEL_IO_PRIORITY: AtomicU16 = AtomicU16::new(0);

pub(super) fn io_target(which: u32, who: u32, ctx: &Context) -> Result<PriorityTarget> {
    // IOPRIO_WHO_* are one-based, PRIO_* are zero-based.
    if !(1..=3).contains(&which) {
        return_errno!(Errno::EINVAL);
    }
    PriorityTarget::new((which - 1) as i32, who, ctx)
}

pub(super) fn includes_kernel_workers(target: &PriorityTarget) -> bool {
    matches!(target, PriorityTarget::User(uid) if uid.is_root())
}

fn default_priority(class: u16, nice: i8) -> u16 {
    (class << CLASS_SHIFT) | ((nice + 20) / 5) as u16
}

pub(super) fn sys_ioprio_get(which: u32, who: u32, ctx: &Context) -> Result<SyscallReturn> {
    let target = io_target(which, who, ctx)?;
    let raw = matches!(target, PriorityTarget::Thread(_));
    let mut best = includes_kernel_workers(&target).then(|| {
        let priority = KERNEL_IO_PRIORITY.load(Ordering::Relaxed);
        if priority >> CLASS_SHIFT == 0 {
            default_priority(RT, 0)
        } else {
            priority
        }
    });

    for thread in target.threads()? {
        let posix = thread.as_posix_thread().ok_or(Errno::ESRCH)?;
        let mut priority = posix.io_priority();
        if !raw && priority >> CLASS_SHIFT == 0 {
            let policy = thread.sched_attr().policy();
            let class = match policy {
                SchedPolicy::UserIdle(_) => IDLE,
                SchedPolicy::RealTime { .. } | SchedPolicy::Stop => RT,
                _ => BE,
            };
            priority = default_priority(class, policy.nice().value().get());
        }
        best = Some(best.map_or(priority, |old| old.min(priority)));
    }
    Ok(SyscallReturn::Return(best.ok_or(Errno::ESRCH)? as _))
}
