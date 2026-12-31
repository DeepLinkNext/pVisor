// SPDX-License-Identifier: MPL-2.0

//! Symmetric Multi-Processing (SMP) support.
//!
//! This module provides a way to execute code on other processors via inter-
//! processor interrupts.
//!
//! Callers issue work with [`inter_processor_call`]. Remote calls are queued for
//! interrupt-context execution and return a [`PendingIpis`] handle that can be
//! waited on when the caller needs completion.

use alloc::{boxed::Box, collections::VecDeque};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use smallvec::SmallVec;
use spin::Once;

use crate::{
    arch::{irq::HwCpuId, trap::TrapFrame},
    cpu::{CpuId, CpuSet, PinCurrentCpu},
    cpu_local, irq,
    sync::SpinLock,
    util::id_set::Id,
};

/// Executes a function on other processors.
///
/// The provided function `call_fn` will be executed on all target processors
/// specified by `targets`. It can also be executed on the current processor.
/// The function should be short and non-blocking, as it will be executed in
/// interrupt context with interrupts disabled.
///
/// The function `call_fn` will be executed asynchronously on the target
/// processors. However, if called on the current processor, it will be
/// synchronous.
///
/// The returned [`PendingIpis`] can be used to wait until all remote target
/// processors have handled IPIs for this call.
///
/// # Panics
///
/// This function will panic if a hardware error occurs while sending an IPI to
/// a remote processor.
pub fn inter_processor_call(targets: &CpuSet, call_fn: fn()) -> PendingIpis {
    let ipi_sender = IPI_SENDER.get().unwrap();
    ipi_sender.inter_processor_call(targets, call_fn)
}

/// Requests a local interrupt without allocating or enqueuing an IPI callback.
///
/// Pending bottom-half work can run once the caller restores interrupts.
#[cfg(target_arch = "x86_64")]
pub fn kick_local(guard: &irq::DisabledLocalIrqGuard) {
    crate::arch::irq::send_ipi(HwCpuId::read_current(guard), guard)
        .expect("failed to send local interrupt");
}

/// Sends a wake notification without queueing an interrupt callback or waiting.
#[cfg(target_arch = "x86_64")]
pub(crate) fn kick_cpus(targets: &CpuSet) {
    if targets.is_empty() {
        return;
    }
    let sender = IPI_SENDER.get().unwrap();
    let guard = irq::disable_local();
    for cpu in targets.iter() {
        crate::arch::irq::send_ipi(sender.hw_cpu_ids[cpu.as_usize()], &guard)
            .expect("failed to send wake interrupt");
    }
}

/// Pending remote inter-processor calls.
pub struct PendingIpis {
    // Sorted by CPU, with one completion target per CPU.
    targets: SmallVec<[(CpuId, u64); 4]>,
}

// Sequence numbers on the same CPU differ by fewer than 2^63 calls.
fn before(a: u64, b: u64) -> bool {
    a.wrapping_sub(b).cast_signed() < 0
}

impl PendingIpis {
    pub(crate) fn new_empty() -> Self {
        Self {
            targets: SmallVec::new(),
        }
    }

    pub(crate) fn extend(&mut self, other: &Self) {
        for &(cpu, ticket) in &other.targets {
            match self
                .targets
                .binary_search_by_key(&cpu.as_usize(), |(id, _)| id.as_usize())
            {
                Ok(i) if before(self.targets[i].1, ticket) => self.targets[i].1 = ticket,
                Ok(_) => (),
                Err(i) => self.targets.insert(i, (cpu, ticket)),
            }
        }
    }

    /// Waits until all pending remote processors have handled their IPIs.
    ///
    /// # Panics
    ///
    /// This method panics if local IRQs are disabled. Waiting for remote IPIs
    /// with local IRQs disabled can deadlock if one of the remote processors is
    /// also waiting for this processor to handle an IPI.
    pub fn wait(&self) {
        assert!(
            crate::arch::irq::is_local_enabled(),
            "waiting for remote inter-processor calls with IRQs disabled"
        );

        for &(cpu, ticket) in &self.targets {
            let completed = COMPLETED.get_on_cpu(cpu);
            while before(completed.load(Ordering::Acquire), ticket) {
                core::hint::spin_loop();
            }
        }
    }
}

/// A sender that carries necessary information to send inter-processor interrupts.
///
/// The purpose of exporting this type is to enable the users to check whether
/// [`IPI_SENDER`] has been initialized.
pub(crate) struct IpiSender {
    hw_cpu_ids: Box<[HwCpuId]>,
}

/// The [`IpiSender`] singleton.
pub(crate) static IPI_SENDER: Once<IpiSender> = Once::new();

impl IpiSender {
    /// Executes a function on other processors.
    ///
    /// See [`inter_processor_call`] for details. The purpose of exporting this
    /// method is to enable callers to check whether [`IPI_SENDER`] has been
    /// initialized.
    pub(crate) fn inter_processor_call(&self, targets: &CpuSet, call_fn: fn()) -> PendingIpis {
        let irq_guard = irq::disable_local();
        let this_cpu_id = irq_guard.current_cpu();

        let mut call_on_self = false;
        let mut pending_ipis = PendingIpis::new_empty();
        for cpu_id in targets.iter() {
            if cpu_id == this_cpu_id {
                call_on_self = true;
                continue;
            }
            let (ticket, notify) = CALL_QUEUES.get_on_cpu(cpu_id).lock().push(call_fn);
            if notify {
                crate::arch::irq::send_ipi(self.hw_cpu_ids[cpu_id.as_usize()], &irq_guard)
                    .expect("failed to send inter-processor interrupt");
            }
            pending_ipis.targets.push((cpu_id, ticket));
        }
        if call_on_self {
            // Execute the function synchronously.
            call_fn();
        }
        pending_ipis
    }
}

pub(crate) fn request_reschedule(cpu: CpuId) {
    let guard = irq::disable_local();
    if !RESCHEDULE.get_on_cpu(cpu).swap(true, Ordering::Release) {
        let sender = IPI_SENDER.get().unwrap();
        crate::arch::irq::send_ipi(sender.hw_cpu_ids[cpu.as_usize()], &guard)
            .expect("failed to send reschedule interrupt");
    }
}

struct CallQueue {
    calls: VecDeque<fn()>,
    submitted: u64,
}

impl CallQueue {
    const fn new() -> Self {
        Self {
            calls: VecDeque::new(),
            submitted: 0,
        }
    }

    fn push(&mut self, call: fn()) -> (u64, bool) {
        // An empty queue always needs a doorbell, even during a detached batch.
        let notify = self.calls.is_empty();
        self.calls.push_back(call);
        self.submitted = self.submitted.wrapping_add(1);
        (self.submitted, notify)
    }
}

cpu_local! {
    static CALL_QUEUES: SpinLock<CallQueue> = SpinLock::new(CallQueue::new());
    static COMPLETED: AtomicU64 = AtomicU64::new(0);
    static RESCHEDULE: AtomicBool = AtomicBool::new(false);
}

/// Handles inter-processor calls.
///
/// # Safety
///
/// This function must be called from an IRQ handler that can be triggered by
/// inter-processor interrupts.
pub(crate) unsafe fn do_inter_processor_call(_trapframe: &TrapFrame) {
    // No races because we are in IRQs.
    let this_cpu_id = crate::cpu::CpuId::current_racy();

    if RESCHEDULE
        .get_on_cpu(this_cpu_id)
        .swap(false, Ordering::Acquire)
    {
        crate::task::scheduler::request_local_preemption();
    }
    let mut batch = SmallVec::<[fn(); 16]>::new();
    let more = {
        let mut queue = CALL_QUEUES.get_on_cpu(this_cpu_id).lock();
        let n = queue.calls.len().min(batch.capacity());
        batch.extend(queue.calls.drain(..n));
        !queue.calls.is_empty()
    };
    // Only the non-nested local IPI handler publishes completions, in FIFO order.
    let completed = COMPLETED.get_on_cpu(this_cpu_id);
    let mut ticket = completed.load(Ordering::Relaxed);
    for call_fn in batch {
        call_fn();
        ticket = ticket.wrapping_add(1);
        completed.store(ticket, Ordering::Release);
    }
    if more {
        let guard = irq::disable_local();
        crate::arch::irq::send_ipi(HwCpuId::read_current(&guard), &guard)
            .expect("failed to continue inter-processor calls");
    }
}

pub(super) fn init() {
    IPI_SENDER.call_once(|| {
        let hw_cpu_ids = crate::boot::smp::construct_hw_cpu_id_mapping();
        IpiSender { hw_cpu_ids }
    });
}

#[cfg(ktest)]
mod test {
    use core::sync::atomic::{AtomicUsize, Ordering};

    use crate::{
        cpu::{self, PinCurrentCpu},
        prelude::ktest,
        task,
    };

    static IPI_CALL_COUNT: AtomicUsize = AtomicUsize::new(0);

    fn count_ipi_call() {
        IPI_CALL_COUNT.fetch_add(1, Ordering::Relaxed);
    }

    #[ktest]
    fn coalesced_calls_wrap_and_merge() {
        let mut queue = super::CallQueue::new();
        queue.submitted = u64::MAX - 1;
        assert_eq!(queue.push(count_ipi_call), (u64::MAX, true));
        assert_eq!(queue.push(count_ipi_call), (0, false));
        let cpu = cpu::CpuId::bsp();
        let mut old = super::PendingIpis::new_empty();
        old.targets.push((cpu, u64::MAX));
        let mut new = super::PendingIpis::new_empty();
        new.targets.push((cpu, 0));
        old.extend(&new);
        assert_eq!(&old.targets[..], &[(cpu, 0)]);
        assert!(!super::before(0, u64::MAX));
    }

    #[ktest]
    fn pending_ipis_waits_for_all_cpus() {
        let before = IPI_CALL_COUNT.load(Ordering::Relaxed);

        super::inter_processor_call(&cpu::CpuSet::new_full(), count_ipi_call).wait();

        assert_eq!(
            IPI_CALL_COUNT.load(Ordering::Relaxed) - before,
            cpu::num_cpus()
        );
    }

    #[ktest]
    fn inter_processor_call_runs_on_current_cpu() {
        let preempt_guard = task::disable_preempt();
        let before = IPI_CALL_COUNT.load(Ordering::Relaxed);

        super::inter_processor_call(
            &cpu::CpuSet::from(preempt_guard.current_cpu()),
            count_ipi_call,
        )
        .wait();

        assert_eq!(IPI_CALL_COUNT.load(Ordering::Relaxed) - before, 1);
    }

    #[ktest]
    fn pending_ipis_waits_for_remote_cpu() {
        if cpu::num_cpus() < 2 {
            return;
        }

        let preempt_guard = task::disable_preempt();
        let target_cpu = cpu::all_cpus()
            .find(|cpu_id| *cpu_id != preempt_guard.current_cpu())
            .unwrap();
        let before = IPI_CALL_COUNT.load(Ordering::Relaxed);

        super::inter_processor_call(&cpu::CpuSet::from(target_cpu), count_ipi_call).wait();

        assert_eq!(IPI_CALL_COUNT.load(Ordering::Relaxed) - before, 1);
    }

    #[ktest]
    fn pending_ipis_can_be_extended() {
        if cpu::num_cpus() < 2 {
            return;
        }

        let preempt_guard = task::disable_preempt();
        let target_cpu = cpu::all_cpus()
            .find(|cpu_id| *cpu_id != preempt_guard.current_cpu())
            .unwrap();
        let target_cpus = cpu::CpuSet::from(target_cpu);
        let before = IPI_CALL_COUNT.load(Ordering::Relaxed);

        let mut pending_ipis = super::PendingIpis::new_empty();
        pending_ipis.extend(&super::inter_processor_call(&target_cpus, count_ipi_call));
        pending_ipis.extend(&super::inter_processor_call(&target_cpus, count_ipi_call));
        pending_ipis.wait();

        assert_eq!(IPI_CALL_COUNT.load(Ordering::Relaxed) - before, 2);
    }
}
