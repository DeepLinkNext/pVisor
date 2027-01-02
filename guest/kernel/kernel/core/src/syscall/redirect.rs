// SPDX-License-Identifier: MPL-2.0

//! Redirect only register-only calls. Retain the normal return-to-user checks.

use core::mem::offset_of;

use ostd::arch::cpu::context::UserContext;

use super::{arch, profile};
use crate::{
    prelude::*,
    process::signal::HandlePendingSignal,
    vdso::redirect::{Identity, OFFSET, TIME_ENTRY},
    vm::vmar::is_userspace_vaddr,
};

const fn identity_field(number: u64) -> Option<usize> {
    Some(match number {
        arch::SYS_GETPID => offset_of!(Identity, pid),
        arch::SYS_GETTID => offset_of!(Identity, tid),
        arch::SYS_GETUID => offset_of!(Identity, uid),
        arch::SYS_GETEUID => offset_of!(Identity, euid),
        arch::SYS_GETGID => offset_of!(Identity, gid),
        arch::SYS_GETEGID => offset_of!(Identity, egid),
        _ => return None,
    })
}

static SELECTORS: [u8; 256] = {
    let mut table = [u8::MAX; 256];
    let mut nr = 0;
    while nr < table.len() {
        if let Some(field) = identity_field(nr as u64) {
            assert!(field % 4 == 0 && field < 24);
            table[nr] = 1 + (field / 4) as u8;
        }
        nr += 1;
    }
    table[arch::SYS_TIME as usize] = 0;
    table
};

pub(super) fn selector(number: u64) -> u8 {
    SELECTORS.get(number as usize).copied().unwrap_or(u8::MAX)
}

// Called with IRQs masked on the only CPU. Never publish a record or
// acquire a sleeping lock here. Interrupts and exceptions end the grant.
pub(crate) fn repeat(ctx: &Context) -> Option<ostd::user::SyscallRedirect> {
    if !crate::vdso::redirect::enabled()
        || super::fs_trace::enabled()
        || ctx.posix_thread.seccomp.enabled()
        || ostd::log_enabled!(ostd::log::Level::Info)
    {
        return None;
    }
    if selector(ctx.thread_local.orig_syscall_ret()? as u64) == u8::MAX
        || ctx.posix_thread.has_tracee_status()
        || ctx.process.is_stopped()
        || !crate::process::signal::signal_return_idle(ctx)
    {
        return None;
    }
    let start = ctx.user_space().vmar().vdso_redirect_text()? + OFFSET;
    let slot = ctx.thread_local.identity_offset.get();
    Some(ostd::user::SyscallRedirect {
        selectors: &SELECTORS,
        word_target: if slot.is_some() { start } else { 0 },
        null_target: start + TIME_ENTRY,
        offset: slot.unwrap_or_default() as u16,
    })
}

pub(super) fn try_redirect(number: u64, ctx: &Context, regs: &mut UserContext) -> bool {
    let resume = regs.rip();
    let field = match identity_field(number) {
        Some(field) => Some(field),
        None if number == arch::SYS_TIME && regs.rdi() == 0 => None,
        None => return false,
    };
    if !is_userspace_vaddr(resume)
        || resume >= 1 << 47
        || regs.rcx() != resume
        || regs.r11() != regs.rflags()
        || regs.rflags() & 0x10100 != 0
        || ctx.posix_thread.tracer().is_some()
        || ctx.has_pending()
    {
        return false;
    }
    let space = ctx.user_space();
    let vmar = space.vmar();
    let Some(text) = vmar.vdso_redirect_text() else {
        return false;
    };
    let start = text + OFFSET;
    let (target, payload) = if let Some(field) = field {
        let slot = &ctx.thread_local.identity_offset;
        let base = match slot.get() {
            Some(offset) => offset,
            None => {
                let Some(offset) = vmar.publish_identity(ctx) else {
                    return false;
                };
                slot.set(Some(offset));
                offset
            }
        };
        // Byte-swapped for the flag-preserving BSWAP in the continuation.
        let offset = (base + field) as u16;
        (start, resume | ((offset.swap_bytes() as usize) << 48))
    } else {
        (start + TIME_ENTRY, resume)
    };
    regs.set_rax(payload);
    regs.set_rcx(target);
    regs.set_rip(target);
    profile::record_redirect(number);
    true
}
