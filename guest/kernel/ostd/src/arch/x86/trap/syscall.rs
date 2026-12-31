// SPDX-License-Identifier: MPL-2.0 OR MIT
//
// The original source code is from [trapframe-rs](https://github.com/rcore-os/trapframe-rs),
// which is released under the following license:
//
// SPDX-License-Identifier: MIT
//
// Copyright (c) 2020 - 2024 Runji Wang
//
// We make the following new changes:
// * Revise some comments.
//
// These changes are released under the following license:
//
// SPDX-License-Identifier: MPL-2.0

//! Configure fast syscall.

use core::{
    arch::global_asm,
    sync::atomic::{AtomicBool, Ordering},
};

use x86_64::{
    VirtAddr,
    registers::{
        model_specific::{Efer, EferFlags, LStar, SFMask, Star},
        rflags::RFlags,
    },
};

use super::{RawUserContext, gdt};
use crate::{irq::DisabledLocalIrqGuard, mm::PagingConstsTrait};

static GATEWAY_ENABLED: AtomicBool = AtomicBool::new(false);

/// Selects the gateway entry on a uniprocessor after vDSO installation.
/// Call before starting user tasks. SMP retains the ordinary entry.
pub fn enable_syscall_gateway() {
    if crate::cpu::num_cpus() != 1 {
        return;
    }
    let _irq = crate::irq::disable_local();
    GATEWAY_ENABLED.store(true, Ordering::Release);
    configure_entry();
}

#[inline]
pub(in crate::arch) fn gateway_enabled() -> bool {
    GATEWAY_ENABLED.load(Ordering::Acquire)
}

fn configure_entry() {
    let entry = if gateway_enabled() {
        gateway_entry as *const ()
    } else {
        syscall_entry as *const ()
    };
    LStar::write(VirtAddr::new(entry as usize as u64));
}

// TSS.sp2 points at error_code. No state survives re-entry through Rust.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(in crate::arch) struct Gateway {
    selectors: usize,
    null_target: usize,
    word_target: usize,
    offset: usize,
    remaining: usize,
    version_ptr: usize,
    version: usize,
    pub(in crate::arch) cycles: u64,
    pub(in crate::arch) hits: [u8; 8],
}

impl Gateway {
    #[inline]
    pub(in crate::arch) fn prepare(&mut self, hooks: &impl crate::user::UserModeHooks) {
        self.selectors = 0;
        self.cycles = 0;
        self.hits = [0; 8];
        let Some(plan) = hooks.syscall_redirect() else {
            return;
        };
        if plan.null_target >= crate::mm::MAX_USERSPACE_VADDR
            || plan.word_target >= crate::mm::MAX_USERSPACE_VADDR
            || plan.offset > u16::MAX - 20
        {
            return;
        }
        self.selectors = plan.selectors.as_ptr() as usize;
        self.null_target = plan.null_target;
        self.word_target = plan.word_target;
        self.offset = plan.offset as usize;
        self.remaining = 64;
    }

    #[inline]
    pub(in crate::arch) fn set_clock(&mut self, start: Option<&crate::timer::RuntimeSample>) {
        (self.version_ptr, self.version) = start.map_or((0, 0), |sample| sample.redirect_version());
    }
}

crate::const_assert!(core::mem::offset_of!(RawUserContext, gateway) == 20 * 8);
crate::const_assert!(crate::mm::MAX_USERSPACE_VADDR <= 1 << 47);

global_asm!(
    include_str!("syscall.S"),
    USER_END = const crate::mm::MAX_USERSPACE_VADDR,
    SELECTORS = const 8 + core::mem::offset_of!(Gateway, selectors),
    NULL_TARGET = const 8 + core::mem::offset_of!(Gateway, null_target),
    WORD_TARGET = const 8 + core::mem::offset_of!(Gateway, word_target),
    OFFSET = const 8 + core::mem::offset_of!(Gateway, offset),
    REMAINING = const 8 + core::mem::offset_of!(Gateway, remaining),
    HITS = const 8 + core::mem::offset_of!(Gateway, hits),
    VERSION_PTR = const 8 + core::mem::offset_of!(Gateway, version_ptr),
    VERSION = const 8 + core::mem::offset_of!(Gateway, version),
    CYCLES = const 8 + core::mem::offset_of!(Gateway, cycles),
    SAMPLE_USER_END = sym crate::arch::timer::CPU_RUNTIME_ENABLED,
    USER_CS = const gdt::USER_CS.0,
    USER_SS = const gdt::USER_SS.0,
    ADDRESS_WIDTH = const crate::arch::mm::PagingConsts::ADDRESS_WIDTH,
);

/// # Safety
///
/// The caller must ensure that:
/// 1. No preemption can occur during the method.
/// 2. `gdt::init_on_cpu` has been called before.
pub(super) unsafe fn init_on_cpu() {
    // We now assume that all x86-64 CPUs should support the `syscall` and `sysret` instructions.
    // Otherwise, we should check `has_extensions(IsaExtensions::SYSCALL)` here.

    // No races because the caller guarantees that no preemption can occur.
    configure_msrs_racy();

    // SAFETY: Enabling the `syscall` and `sysret` instructions is safe because:
    //  - `configure_msrs_racy` has configured the related MSRs.
    //  - `gdt::init_on_cpu` has configured the kernel's GDT.
    unsafe {
        Efer::update(|efer| {
            efer.insert(EferFlags::SYSTEM_CALL_EXTENSIONS);
        });
    }
}

/// Configures the kernel's syscall selectors, entry point, and flags mask.
pub(in crate::arch) fn configure_msrs(_irq_guard: &DisabledLocalIrqGuard) {
    // No races due to `_irq_guard`.
    configure_msrs_racy();
}

fn configure_msrs_racy() {
    // Flags to clear on syscall.
    //
    // Linux 5.0 uses TF|DF|IF|IOPL|AC|NT. Reference:
    // <https://github.com/torvalds/linux/blob/v5.0/arch/x86/kernel/cpu/common.c#L1559-L1562>
    const RFLAGS_MASK: u64 = 0x47700;

    // SAFETY: The syscall selectors, entry point, and flags mask are set
    // correctly according to the kernel implementation.
    unsafe {
        Star::write_raw(gdt::SYSRET_SEL.0, gdt::SYSCALL_SEL.0);
        configure_entry();
        SFMask::write(RFlags::from_bits(RFLAGS_MASK).unwrap());
    }
}

unsafe extern "C" {
    unsafe fn gateway_entry();
    unsafe fn syscall_entry();
    unsafe fn syscall_return(regs: &mut RawUserContext) -> u64;
}

impl RawUserContext {
    // Specialize both sides of the trap so ordinary entry has no gateway
    // stores, counter loads or cycle correction.
    #[inline(always)]
    pub(in crate::arch) fn run_interval<const GATEWAY: bool>(
        &mut self,
        hooks: &impl crate::user::UserModeHooks,
        guard: &DisabledLocalIrqGuard,
    ) {
        if GATEWAY {
            self.gateway.prepare(hooks);
        }
        let finish = hooks.pre_user_run(guard);
        let start = crate::timer::sample_cpu_runtime(guard);
        if GATEWAY {
            self.gateway.set_clock(start.as_ref());
        }
        let tsc = self.run(guard);
        finish(crate::user::UserRunEnd {
            start,
            tsc,
            redirect_cycles: if GATEWAY { self.gateway.cycles } else { 0 },
            redirect_hits: if GATEWAY { self.gateway.hits } else { [0; 8] },
        });
    }

    /// Runs user space until a trap, returning the entry TSC or zero if not sampled.
    ///
    /// On return, the context will be reset to the status before the trap.
    /// Trap reason and error code will be placed at `trap_num` and `error_code`.
    ///
    /// If the trap was triggered by `syscall` instruction, the `trap_num` will be set to `0x100`.
    ///
    /// If `trap_num` is `0x100`, it will go user by `sysret` (`rcx` and `r11` are dropped),
    /// otherwise it will use `iret`.
    fn run(&mut self, _guard: &DisabledLocalIrqGuard) -> u64 {
        // The guard keeps kernel IRQs disabled around the assembly's SWAPGS.
        // The user return restores user flags and the next entry masks IRQs.
        unsafe { syscall_return(self) }
    }
}
