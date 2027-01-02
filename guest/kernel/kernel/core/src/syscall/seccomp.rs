// SPDX-License-Identifier: MPL-2.0

//! Seccomp filter mode. Only verified, forward-only classic BPF is admitted.

use ostd::{arch::cpu::context::UserContext, mm::VmIo, user::UserContextApi};
use spin::Once;

use super::SyscallReturn;
use crate::{
    cpu::LinuxAbi,
    prelude::*,
    process::{
        TermStatus,
        credentials::capabilities::CapSet,
        posix_thread::{AsPosixThread, do_exit, do_exit_group},
        signal::constants::SIGSYS,
    },
    security::lsm::hooks as lsm_hooks,
};

pub(super) const MODE_FILTER: u32 = 2;
const SET_MODE_FILTER: u32 = 1;
const TSYNC: u32 = 1;
const MAX_INSNS: usize = 4096;
const MAX_PATH: usize = 32768;
const ACTION: u32 = 0xffff0000;
const KILL_PROCESS: u32 = 0x80000000;
const KILL_THREAD: u32 = 0;
const ERRNO: u32 = 0x00050000;
const ALLOW: u32 = 0x7fff0000;

#[cfg(target_arch = "x86_64")]
const AUDIT_ARCH: u32 = 0xc000003e;
#[cfg(target_arch = "aarch64")]
const AUDIT_ARCH: u32 = 0xc00000b7;

#[repr(C)]
#[derive(Clone, Copy, Pod)]
struct SockFprog {
    len: u16,
    padding: [u8; 6],
    filter: Vaddr,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Pod)]
struct Instruction {
    code: u16,
    jt: u8,
    jf: u8,
    k: u32,
}

const LD_W_ABS: u16 = 0x20;
const AND_K: u16 = 0x54;
const JA: u16 = 0x05;
const JEQ_K: u16 = 0x15;
const JGT_K: u16 = 0x25;
const JGE_K: u16 = 0x35;
const JSET_K: u16 = 0x45;
const RET_K: u16 = 0x06;

struct Program(Vec<Instruction>);

impl Program {
    fn copy_from_user(ctx: &Context, addr: Vaddr) -> Result<Self> {
        let user = ctx.user_space();
        let header: SockFprog = user.read_val(addr)?;
        let len = usize::from(header.len);
        if !(1..=MAX_INSNS).contains(&len) {
            return_errno!(Errno::EINVAL);
        }
        if !ctx.posix_thread.credentials().no_new_privs() {
            lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
                ctx.thread_local.borrow_user_ns().as_ref(),
                ctx.posix_thread,
                CapSet::SYS_ADMIN,
            ))
            .map_err(|_| Error::new(Errno::EACCES))?;
        }
        let mut code = Vec::new();
        code.try_reserve_exact(len).map_err(|_| Errno::ENOMEM)?;
        code.resize(len, Instruction::default());
        user.read_slice(header.filter, &mut code)?;
        for (pc, insn) in code.iter().enumerate() {
            let remaining = len - pc - 1;
            let valid = match insn.code {
                LD_W_ABS => remaining > 0 && insn.k < 64 && insn.k.is_multiple_of(4),
                AND_K => remaining > 0,
                JA => (insn.k as usize) < remaining,
                JEQ_K | JGT_K | JGE_K | JSET_K => usize::from(insn.jt.max(insn.jf)) < remaining,
                RET_K => matches!(insn.k & ACTION, ALLOW | ERRNO | KILL_THREAD | KILL_PROCESS),
                _ => false,
            };
            if !valid {
                return_errno!(Errno::EINVAL);
            }
        }
        Ok(Self(code))
    }

    fn evaluate(&self, data: &[u32; 16]) -> u32 {
        let mut a = 0;
        let mut pc = 0;
        loop {
            let insn = self.0[pc];
            pc += 1;
            match insn.code {
                LD_W_ABS => a = data[insn.k as usize / 4],
                AND_K => a &= insn.k,
                JA => pc += insn.k as usize,
                RET_K => return insn.k,
                op => {
                    let take = match op {
                        JEQ_K => a == insn.k,
                        JGT_K => a > insn.k,
                        JGE_K => a >= insn.k,
                        JSET_K => a & insn.k != 0,
                        _ => unreachable!(),
                    };
                    pc += usize::from(if take { insn.jt } else { insn.jf });
                }
            }
        }
    }
}

type Chain = Vec<Arc<Program>>;

/// Unfiltered threads need neither allocation nor a lock on syscall entry.
#[derive(Default)]
pub(crate) struct FilterState(Once<RwLock<Arc<Chain>>>);

impl FilterState {
    pub(crate) fn enabled(&self) -> bool {
        self.0.get().is_some()
    }

    pub(crate) fn mode(&self) -> u32 {
        if self.enabled() { MODE_FILTER } else { 0 }
    }

    pub(crate) fn count(&self) -> usize {
        self.0.get().map_or(0, |chain| chain.read().len())
    }

    fn snapshot(&self) -> Option<Arc<Chain>> {
        self.0.get().map(|chain| chain.read().clone())
    }

    fn publish(&self, chain: Arc<Chain>) {
        if let Some(current) = self.0.get() {
            *current.write() = chain;
        } else {
            self.0.call_once(|| RwLock::new(chain));
        }
    }

    pub(crate) fn inherit(&self, parent: &Self) {
        if let Some(chain) = parent.snapshot() {
            self.publish(chain);
        }
    }

    fn is_ancestor(&self, other: &[Arc<Program>]) -> bool {
        self.snapshot().is_none_or(|chain| {
            chain.len() <= other.len() && chain.iter().zip(other).all(|(a, b)| Arc::ptr_eq(a, b))
        })
    }
}

pub(super) fn sys_seccomp(
    operation: u32,
    flags: u32,
    arg: Vaddr,
    ctx: &Context,
) -> Result<SyscallReturn> {
    if operation != SET_MODE_FILTER {
        return_errno!(Errno::EINVAL);
    }
    install(flags, arg, ctx)
}

pub(super) fn install(flags: u32, arg: Vaddr, ctx: &Context) -> Result<SyscallReturn> {
    if flags & !TSYNC != 0 {
        return_errno!(Errno::EINVAL);
    }
    let program = Program::copy_from_user(ctx, arg)?;
    // All writers, including clone, serialize on the thread group. Check every
    // sibling before publishing so a failed TSYNC doesn't modify any thread.
    let tasks = ctx.process.tasks().lock();
    if tasks.in_execve() {
        return_errno!(Errno::EAGAIN);
    }
    let current = ctx.posix_thread;
    let existing = current.seccomp.snapshot();
    let previous = existing.as_deref().map_or(&[][..], Vec::as_slice);
    let cost = previous.iter().map(|p| p.0.len() + 4).sum::<usize>();
    if cost + program.0.len() > MAX_PATH {
        return_errno!(Errno::ENOMEM);
    }
    let peers = || {
        tasks
            .as_slice()
            .iter()
            .map(|task| task.as_posix_thread().unwrap())
            .filter(|thread| !core::ptr::eq(*thread, current))
    };
    if flags == TSYNC
        && let Some(peer) = peers().find(|p| !p.seccomp.is_ancestor(previous))
    {
        return Ok(SyscallReturn::Return(peer.tid() as isize));
    }
    let mut chain = Vec::new();
    chain
        .try_reserve_exact(previous.len() + 1)
        .map_err(|_| Errno::ENOMEM)?;
    chain.extend_from_slice(previous);
    chain.push(Arc::try_new(program).map_err(|_| Errno::ENOMEM)?);
    current
        .seccomp
        .publish(Arc::try_new(chain).map_err(|_| Errno::ENOMEM)?);
    if flags == TSYNC {
        for peer in peers() {
            peer.inherit_seccomp(current);
        }
    }
    Ok(SyscallReturn::Return(0))
}

pub(super) fn enforce(ctx: &Context, regs: &mut UserContext) -> Option<SyscallReturn> {
    let chain = ctx.posix_thread.seccomp.snapshot()?;
    // seccomp_data: nr, arch, instruction pointer, six 64-bit arguments.
    let mut data = [0u32; 16];
    data[0] = regs.syscall_num() as u32;
    data[1] = AUDIT_ARCH;
    for (pair, value) in data[2..]
        .chunks_exact_mut(2)
        .zip(core::iter::once(regs.instruction_pointer()).chain(regs.syscall_args()))
    {
        pair[0] = value as u32;
        pair[1] = (value >> 32) as u32;
    }
    // Signed action ordering is Linux's precedence; the newest wins ties.
    let mut result = ALLOW;
    for filter in chain.iter().rev() {
        let action = filter.evaluate(&data);
        if ((action & ACTION) as i32) < ((result & ACTION) as i32) {
            result = action;
        }
    }
    match result & ACTION {
        ALLOW => return None,
        ERRNO => {
            return Some(SyscallReturn::Return(
                -((result & 0xffff).min(4095) as isize),
            ));
        }
        KILL_THREAD => do_exit(TermStatus::Killed(SIGSYS), ctx, regs),
        _ => do_exit_group(TermStatus::Killed(SIGSYS), ctx, regs),
    }
    Some(SyscallReturn::NoReturn)
}
