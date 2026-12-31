// SPDX-License-Identifier: MPL-2.0

use super::SyscallReturn;
use crate::{
    prelude::*,
    process::{Pgid, Uid, pid_table, posix_thread::AsPosixThread},
    thread::{Thread, Tid},
};

pub(super) fn sys_get_priority(which: i32, who: u32, ctx: &Context) -> Result<SyscallReturn> {
    let prio_target = PriorityTarget::new(which, who, ctx)?;
    debug!("get_priority prio_target: {:?}", prio_target);

    let nice = prio_target
        .threads()?
        .iter()
        .map(|thread| thread.sched_attr().policy().nice())
        .min()
        .ok_or(Errno::ESRCH)?;
    // The raw Linux syscall maps nice [-20, 19] to [40, 1].
    Ok(SyscallReturn::Return((20 - nice.value().get()) as _))
}

#[derive(Debug)]
pub(super) enum PriorityTarget {
    Thread(Tid),
    ProcessGroup(Pgid),
    User(Uid),
}

impl PriorityTarget {
    pub(super) fn threads(self) -> Result<Vec<Arc<Thread>>> {
        let table = pid_table::pid_table_mut();
        if let Self::Thread(tid) = self {
            return Ok(vec![table.get_thread(tid).ok_or(Errno::ESRCH)?]);
        }
        let threads: Vec<_> = table
            .iter_threads()
            .filter(|thread| {
                let Some(posix) = thread.as_posix_thread() else {
                    return false;
                };
                match self {
                    Self::ProcessGroup(id) => posix
                        .weak_process()
                        .upgrade()
                        .is_some_and(|p| p.pgid() == id),
                    Self::User(uid) => posix.credentials().ruid() == uid,
                    Self::Thread(_) => unreachable!(),
                }
            })
            .collect();
        if threads.is_empty() {
            return_errno!(Errno::ESRCH);
        }
        Ok(threads)
    }

    pub(super) fn new(which: i32, who: u32, ctx: &Context) -> Result<Self> {
        let which = Which::try_from(which)
            .map_err(|_| Error::with_message(Errno::EINVAL, "invalid which value"))?;
        Ok(match which {
            Which::PRIO_PROCESS => {
                let tid = if who == 0 {
                    ctx.posix_thread.tid()
                } else {
                    who as Tid
                };
                Self::Thread(tid)
            }
            Which::PRIO_PGRP => {
                let pgid = if who == 0 {
                    ctx.process.pgid()
                } else {
                    who as Pgid
                };
                Self::ProcessGroup(pgid)
            }
            Which::PRIO_USER => {
                let uid = if who == 0 {
                    ctx.posix_thread.credentials().ruid()
                } else {
                    Uid::new(who)
                };
                Self::User(uid)
            }
        })
    }
}

#[expect(non_camel_case_types)]
#[repr(i32)]
#[derive(Clone, Debug, TryFromInt)]
pub(super) enum Which {
    PRIO_PROCESS = 0,
    PRIO_PGRP = 1,
    PRIO_USER = 2,
}
