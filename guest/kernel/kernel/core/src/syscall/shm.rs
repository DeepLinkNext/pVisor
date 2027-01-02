// SPDX-License-Identifier: MPL-2.0

use ostd::mm::VmIo;

use super::SyscallReturn;
use crate::{ipc::IpcControlCmd, prelude::*};

pub(super) fn sys_shmget(
    key: i32,
    size: usize,
    flags: u32,
    ctx: &Context,
) -> Result<SyscallReturn> {
    let ns = ctx.thread_local.borrow_ns_proxy();
    let id = ns.unwrap().ipc_ns().shmget(ctx, key, size, flags)?;
    Ok(SyscallReturn::Return(id as isize))
}

pub(super) fn sys_shmat(id: i32, addr: Vaddr, flags: u32, ctx: &Context) -> Result<SyscallReturn> {
    let ns = ctx.thread_local.borrow_ns_proxy();
    let base = ns.unwrap().ipc_ns().shmat(ctx, id, addr, flags)?;
    Ok(SyscallReturn::Return(base as isize))
}

pub(super) fn sys_shmdt(base: Vaddr, ctx: &Context) -> Result<SyscallReturn> {
    let ns = ctx.thread_local.borrow_ns_proxy();
    ns.unwrap().ipc_ns().shmdt(ctx, base)?;
    Ok(SyscallReturn::Return(0))
}

pub(super) fn sys_shmctl(id: i32, cmd: i32, buf: Vaddr, ctx: &Context) -> Result<SyscallReturn> {
    let ns = ctx.thread_local.borrow_ns_proxy();
    let ipc = ns.unwrap().ipc_ns();
    match IpcControlCmd::try_from(cmd)? {
        IpcControlCmd::IPC_RMID => ipc.remove_shm(ctx, id)?,
        IpcControlCmd::IPC_STAT => {
            let status = ipc.stat_shm(ctx, id)?;
            ctx.user_space().write_val(buf, &status)?;
        }
        _ => return_errno!(Errno::EINVAL),
    }
    Ok(SyscallReturn::Return(0))
}
