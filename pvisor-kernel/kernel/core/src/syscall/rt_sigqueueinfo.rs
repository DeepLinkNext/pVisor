// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::{
    prelude::*,
    process::{
        Pid, kill,
        signal::{
            c_types::siginfo_t,
            constants::SI_TKILL,
            sig_num::SigNum,
            signals::{Signal, raw::RawSignal},
        },
        tgkill,
    },
    thread::Tid,
};

pub(super) fn sys_rt_sigqueueinfo(
    pid: Pid,
    sig: i32,
    addr: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    queue(None, pid, sig, addr, ctx)
}

pub(super) fn sys_rt_tgsigqueueinfo(
    tgid: Pid,
    tid: Tid,
    sig: i32,
    addr: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    queue(Some(tgid), tid, sig, addr, ctx)
}

fn queue(
    tgid: Option<Pid>,
    tid: Tid,
    sig: i32,
    addr: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let mut info = ctx.user_space().read_val::<siginfo_t>(addr)?;
    if tgid.is_some_and(|pid| pid.cast_signed() <= 0 || tid.cast_signed() <= 0) {
        return_errno!(Errno::EINVAL);
    }
    if tid != ctx.posix_thread.tid() && (info.si_code >= 0 || info.si_code == SI_TKILL) {
        return_errno!(Errno::EPERM);
    }
    let signal = if sig == 0 {
        None
    } else {
        let num = SigNum::try_from(u8::try_from(sig).map_err(|_| Error::new(Errno::EINVAL))?)?;
        info.si_signo = i32::from(num.as_u8());
        Some(Box::new(RawSignal::new(info)) as Box<dyn Signal>)
    };
    if tgid.is_some() {
        tgkill(tid, tgid, signal, ctx)?;
    } else {
        kill(tid, signal, ctx)?;
    }
    Ok(SyscallReturn::Return(0))
}
