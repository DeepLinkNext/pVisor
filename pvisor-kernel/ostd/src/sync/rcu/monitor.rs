// SPDX-License-Identifier: MPL-2.0

use alloc::collections::LinkedList;
use core::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Acquire, Release},
};

use crate::{
    cpu::{CpuId, CpuSet, PinCurrentCpu},
    cpu_local_cell,
    prelude::*,
    sync::SpinLock,
    task::atomic_mode::AsAtomicModeGuard,
};

cpu_local_cell! {
    static REPORTED: u64 = 0;
}

const CALLBACK_BUDGET: usize = 32;
type Callbacks = LinkedList<Box<dyn FnOnce() + Send>>;

pub(super) struct RcuMonitor {
    // Zero means idle. Only hints for skipping the lock; state is authoritative.
    active: AtomicU64,
    draining: AtomicBool,
    state: SpinLock<State>,
}

impl RcuMonitor {
    pub(super) fn new() -> Self {
        Self {
            active: AtomicU64::new(0),
            draining: AtomicBool::new(false),
            state: SpinLock::new(State::new()),
        }
    }

    pub(super) fn try_register_halt(&self, cpu: CpuId) -> bool {
        let mut state = self.state.disable_irq().lock();
        if state.pending.contains(cpu) || !state.ready.is_empty() {
            return false;
        }
        state.halted.add(cpu);
        true
    }

    pub(super) fn unregister_halt(&self, cpu: CpuId) {
        self.state.disable_irq().lock().halted.remove(cpu);
    }

    #[inline]
    pub(super) unsafe fn finish_grace_period(&self) {
        let active = self.active.load(Acquire);
        if (active == 0 || REPORTED.load() == active) && !self.draining.load(Acquire) {
            return;
        }
        self.report_and_drain();
    }

    // Keep the callback batch off the stack on ordinary returns to userspace.
    #[inline(never)]
    fn report_and_drain(&self) {
        let mut state = self.state.disable_irq().lock();
        let cpu = state.as_atomic_mode_guard().current_cpu();
        let mut wake = None;
        if state.pending.contains(cpu) {
            REPORTED.store(state.generation);
            state.pending.remove(cpu);
            if state.pending.is_empty() {
                let mut completed = core::mem::take(&mut state.current);
                state.ready.append(&mut completed);
                wake = self.advance(&mut state);
            }
        }
        let batch = state.take_ready();
        self.draining.store(!state.ready.is_empty(), Release);
        drop(state);
        kick(wake);
        for callback in batch {
            callback();
        }
    }

    pub(super) fn after_grace_period<F>(&self, f: F)
    where
        F: FnOnce() + Send + 'static,
    {
        // Allocate both the closure and its queue link outside the IRQ-off lock.
        let mut entry = Callbacks::new();
        entry.push_back(Box::new(f));
        let mut state = self.state.disable_irq().lock();
        state.next.append(&mut entry);
        if !state.current.is_empty() {
            return;
        }
        let wake = self.advance(&mut state);
        drop(state);
        kick(wake);
    }

    fn advance(&self, state: &mut State) -> Option<CpuSet> {
        if state.next.is_empty() {
            self.active.store(0, Release);
            return None;
        }
        state.current = core::mem::take(&mut state.next);
        state.generation = state.generation.wrapping_add(1).max(1);
        state.pending.add_all();
        self.active.store(state.generation, Release);
        // A later halt sees its pending bit under this same lock and cannot sleep.
        (!state.halted.is_empty()).then(|| state.halted.clone())
    }
}

fn kick(_wake: Option<CpuSet>) {
    #[cfg(target_arch = "x86_64")]
    if let Some(cpus) = _wake {
        crate::smp::kick_cpus(&cpus);
    }
}

struct State {
    generation: u64,
    pending: CpuSet,
    halted: CpuSet,
    current: Callbacks,
    next: Callbacks,
    ready: Callbacks,
}

impl State {
    fn new() -> Self {
        Self {
            generation: 0,
            pending: CpuSet::new_empty(),
            halted: CpuSet::new_empty(),
            current: Callbacks::new(),
            next: Callbacks::new(),
            ready: Callbacks::new(),
        }
    }

    fn take_ready(&mut self) -> Callbacks {
        let mut batch = core::mem::take(&mut self.ready);
        if batch.len() > CALLBACK_BUDGET {
            self.ready = batch.split_off(CALLBACK_BUDGET);
        }
        batch
    }
}

#[cfg(ktest)]
mod test {
    use super::*;

    #[ktest]
    fn callbacks_cross_batches_in_order_and_stay_in_their_generation() {
        use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};
        let count = Arc::new(AtomicUsize::new(0));
        let mut state = State::new();
        let n = 257;
        for i in 0..n {
            let count = count.clone();
            state.next.push_back(Box::new(move || {
                assert_eq!(count.fetch_add(1, Relaxed), i);
            }));
        }
        state.ready.append(&mut state.next);
        state
            .next
            .push_back(Box::new(|| panic!("next grace period")));
        while !state.ready.is_empty() {
            for callback in state.take_ready() {
                callback();
            }
        }
        assert_eq!(count.load(Relaxed), n);
        assert_eq!(state.next.len(), 1);
    }

    #[ktest]
    fn ready_budget_preserves_next_generation() {
        let mut state = State::new();
        for _ in 0..=CALLBACK_BUDGET {
            state.ready.push_back(Box::new(|| {}));
        }
        state.next.push_back(Box::new(|| {}));
        assert_eq!(state.take_ready().len(), CALLBACK_BUDGET);
        assert_eq!(state.take_ready().len(), 1);
        assert!(state.take_ready().is_empty());
        assert_eq!(state.next.len(), 1);
    }
}
