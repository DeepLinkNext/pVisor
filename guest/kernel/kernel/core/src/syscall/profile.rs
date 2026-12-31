// SPDX-License-Identifier: MPL-2.0

//! Opt-in, guest-wide syscall dispatch counts. Never collect arguments or pointers.

use core::sync::atomic::{AtomicU64, Ordering};

use ostd::{boot::boot_info, cpu::CpuId, util::id_set::Id};
use spin::Once;

use crate::prelude::*;

const SLOTS: usize = 512;
#[cfg(target_arch = "x86_64")]
const REDIRECTS: &[(u64, &str)] = &[
    (super::arch::SYS_GETPID, "REDIRECT_GETPID"),
    (super::arch::SYS_GETTID, "REDIRECT_GETTID"),
    (super::arch::SYS_GETUID, "REDIRECT_GETUID"),
    (super::arch::SYS_GETEUID, "REDIRECT_GETEUID"),
    (super::arch::SYS_GETGID, "REDIRECT_GETGID"),
    (super::arch::SYS_GETEGID, "REDIRECT_GETEGID"),
    (super::arch::SYS_TIME, "REDIRECT_TIME"),
];
#[cfg(not(target_arch = "x86_64"))]
const REDIRECTS: &[(u64, &str)] = &[];
static COUNTS: Once<Vec<Box<[AtomicU64]>>> = Once::new();
#[cfg(target_arch = "x86_64")]
static GATEWAY_HITS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn init() {
    if boot_info()
        .kernel_cmdline
        .split_ascii_whitespace()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "pvisor_syscall_profile=1")
    {
        COUNTS.call_once(|| {
            (0..ostd::cpu::num_cpus())
                .map(|_| {
                    (0..SLOTS + REDIRECTS.len())
                        .map(|_| AtomicU64::new(0))
                        .collect()
                })
                .collect()
        });
    }
}

pub(crate) fn enabled() -> bool {
    COUNTS.get().is_some()
}

#[inline]
pub(super) fn record(number: u64) {
    if let Some(counts) = COUNTS.get() {
        // CPU selection is only for sharding. Migration cannot lose increments.
        let cpu = CpuId::current_racy().as_usize();
        counts[cpu][number.min((SLOTS - 1) as u64) as usize].fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(target_arch = "x86_64")]
pub(super) fn record_redirect(number: u64) {
    if let Some(counts) = COUNTS.get()
        && let Some(index) = REDIRECTS.iter().position(|&(nr, _)| nr == number)
    {
        let cpu = CpuId::current_racy().as_usize();
        counts[cpu][SLOTS + index].fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(target_arch = "x86_64")]
pub(crate) fn record_gateway(counts: [u8; 8]) {
    // Only single-vCPU guests issue grants. Flush before handling the trap.
    let cpu = &COUNTS.get().unwrap()[0];
    for (index, &(number, _)) in REDIRECTS.iter().enumerate() {
        let hits = u64::from(counts[super::redirect::selector(number) as usize]);
        if hits != 0 {
            cpu[number as usize].fetch_add(hits, Ordering::Relaxed);
            cpu[SLOTS + index].fetch_add(hits, Ordering::Relaxed);
            GATEWAY_HITS.fetch_add(hits, Ordering::Relaxed);
        }
    }
}

pub(crate) fn visit(mut emit: impl FnMut(&str, u64) -> Result<()>) -> Result<()> {
    let counts = COUNTS.get().ok_or(Errno::ENOENT)?;
    let mut other = 0u64;
    for index in 0..SLOTS {
        let total = counts.iter().fold(0u64, |sum, cpu| {
            sum.wrapping_add(cpu[index].load(Ordering::Relaxed))
        });
        if let Some(name) = super::arch::syscall_name(index as u64) {
            emit(name, total)?;
        } else {
            other = other.wrapping_add(total);
        }
    }
    for (index, &(_, name)) in REDIRECTS.iter().enumerate() {
        let count = counts
            .iter()
            .map(|cpu| cpu[SLOTS + index].load(Ordering::Relaxed))
            .sum();
        emit(name, count)?;
    }
    #[cfg(target_arch = "x86_64")]
    emit("GATEWAY_HITS", GATEWAY_HITS.load(Ordering::Relaxed))?;
    emit("OTHER", other)
}
