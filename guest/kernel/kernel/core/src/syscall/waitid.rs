// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::{
    prelude::*,
    process::{
        ProcessFilter, WaitOptions, WaitStatus, do_wait,
        posix_thread::AsPosixThread,
        signal::{
            c_types::siginfo_t,
            constants::{CLD_CONTINUED, CLD_STOPPED, CLD_TRAPPED, SIGCHLD, SIGCONT},
        },
    },
};

pub(super) fn sys_waitid(
    which: u64,
    upid: u64,
    infoq_addr: u64,
    options: u64,
    _rusage_addr: u64,
    ctx: &Context,
) -> Result<SyscallReturn> {
    // FIXME: what does rusage use for?
    let process_filter = ProcessFilter::from_which_and_id(which, upid as _, ctx)?;
    let wait_options = WaitOptions::from_bits(options as u32)
        .ok_or_else(|| Error::with_message(Errno::EINVAL, "invalid options"))?;

    // Check for waitid options
    if !wait_options
        .intersects(WaitOptions::WSTOPPED | WaitOptions::WCONTINUED | WaitOptions::WEXITED)
    {
        return_errno_with_message!(
            Errno::EINVAL,
            "at least one of WSTOPPED, WCONTINUED, or WEXITED should be specified"
        );
    }

    let wait_status = do_wait(process_filter, wait_options, ctx).map_err(|err| match err.error() {
        Errno::EINTR => Error::new(Errno::ERESTARTSYS),
        _ => err,
    });

    if infoq_addr != 0 {
        let siginfo = match wait_status {
            Ok(Some(ref status)) => child_info(status),
            // Linux clears the result on both WNOHANG and ECHILD.
            Ok(None) => siginfo_t::default(),
            Err(ref err) if err.error() == Errno::ECHILD => siginfo_t::default(),
            Err(err) => return Err(err),
        };

        ctx.user_space().write_val(infoq_addr as usize, &siginfo)?;
    }

    wait_status?;
    Ok(SyscallReturn::Return(0))
}

fn child_info(wait_status: &WaitStatus) -> siginfo_t {
    let pid = wait_status.pid();
    let uid = wait_status.uid();
    let (code, status) = match wait_status {
        WaitStatus::Zombie(process) => {
            return siginfo_t::child_exit(SIGCHLD, pid, uid, process.status().exit_code());
        }
        WaitStatus::Stop(_process, signum) => (CLD_STOPPED, signum.as_u8() as i32),
        WaitStatus::Continue(_) => (CLD_CONTINUED, SIGCONT.as_u8() as i32),
        WaitStatus::TraceeExit(thread) => {
            let exit_code = thread.as_posix_thread().unwrap().exit_code();
            return siginfo_t::child_exit(SIGCHLD, pid, uid, exit_code);
        }
        WaitStatus::TraceeStop(_, status) => (CLD_TRAPPED, status.to_waitid_si_status()),
    };
    let mut info = siginfo_t::new(SIGCHLD, code);
    info.set_pid_uid(pid, uid);
    info.set_status(status);
    info
}
