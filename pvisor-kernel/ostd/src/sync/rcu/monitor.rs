// SPDX-License-Identifier: MPL-2.0

use alloc::collections::LinkedList;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use crate::{
    cpu::{AtomicCpuSet, CpuId, CpuSet, PinCurrentCpu},
    prelude::*,
    sync::SpinLock,
    task::atomic_mode::AsAtomicModeGuard,
};

/// A RCU monitor ensures the completion of _grace periods_ by keeping track
/// of each CPU's passing _quiescent states_.
pub(super) struct RcuMonitor {
    is_monitoring: AtomicBool,
    state: SpinLock<State>,
}

impl RcuMonitor {
    /// Creates a new RCU monitor.
    ///
    /// This function is used to initialize a singleton instance of `RcuMonitor`.
    /// The singleton instance is globally accessible via the `RCU_MONITOR`.
    pub(super) fn new() -> Self {
        Self {
            is_monitoring: AtomicBool::new(false),
            state: SpinLock::new(State::new()),
        }
    }

    pub(super) fn try_register_halt(&self, cpu: CpuId) -> bool {
        let mut state = self.state.disable_irq().lock();
        if state.current_gp.needs_report(cpu) {
            return false;
        }
        state.halted.add(cpu);
        true
    }

    pub(super) fn unregister_halt(&self, cpu: CpuId) {
        self.state.disable_irq().lock().halted.remove(cpu);
    }

    pub(super) unsafe fn finish_grace_period(&self) {
        // Fast path
        if !self.is_monitoring.load(Relaxed) {
            return;
        }

        // Check if the current GP is complete after passing the quiescent state
        // on the current CPU. If GP is complete, take the callbacks of the current
        // GP.
        let callbacks = {
            let mut state = self.state.disable_irq().lock();
            let cpu = state.as_atomic_mode_guard().current_cpu();
            if state.current_gp.is_complete() {
                return;
            }

            state.current_gp.finish_grace_period(cpu);
            if !state.current_gp.is_complete() {
                return;
            }

            // Now that the current GP is complete, take its callbacks
            let current_callbacks = state.current_gp.take_callbacks();

            // Check if we need to watch for a next GP
            if !state.next_callbacks.is_empty() {
                let callbacks = core::mem::take(&mut state.next_callbacks);
                state.start_grace_period(callbacks);
            } else {
                self.is_monitoring.store(false, Relaxed);
            }

            current_callbacks
        };

        // Invoke the callbacks to notify the completion of GP
        for f in callbacks.into_iter().flatten() {
            (f)();
        }
    }

    pub(super) fn after_grace_period<F>(&self, f: F)
    where
        F: FnOnce() + Send + 'static,
    {
        let callback = Box::new(f);
        let mut state = self.state.disable_irq().lock();
        enqueue(&mut state.next_callbacks, callback);

        if !state.current_gp.is_complete() {
            return;
        }

        let callbacks = core::mem::take(&mut state.next_callbacks);
        self.is_monitoring.store(true, Relaxed);
        state.start_grace_period(callbacks);
    }
}

struct State {
    current_gp: GracePeriod,
    next_callbacks: Callbacks,
    halted: CpuSet,
}

impl State {
    fn new() -> Self {
        Self {
            current_gp: GracePeriod::new(),
            next_callbacks: Callbacks::new(),
            halted: CpuSet::new_empty(),
        }
    }

    fn start_grace_period(&mut self, callbacks: Callbacks) {
        self.current_gp.restart(callbacks);
        // An IRQ can run RCU readers. Wake halted CPUs to report from task context.
        #[cfg(target_arch = "x86_64")]
        crate::smp::kick_cpus(&self.halted);
    }
}

type Callback = Box<dyn FnOnce() + Send + 'static>;
type Callbacks = LinkedList<Vec<Callback>>;

// Large invalidations can queue thousands of callbacks before the next quiescent state.
// Keep each allocation small and move a complete grace period in O(1).
const CALLBACKS_PER_BLOCK: usize = 128;

fn enqueue(callbacks: &mut Callbacks, callback: Callback) {
    if let Some(tail) = callbacks.back_mut()
        && tail.len() < CALLBACKS_PER_BLOCK
    {
        tail.push(callback);
    } else {
        let mut block = Vec::with_capacity(if callbacks.is_empty() {
            4
        } else {
            CALLBACKS_PER_BLOCK
        });
        block.push(callback);
        callbacks.push_back(block);
    }
}

struct GracePeriod {
    callbacks: Callbacks,
    cpu_mask: AtomicCpuSet,
    is_complete: bool,
}

impl GracePeriod {
    fn new() -> Self {
        Self {
            callbacks: Callbacks::new(),
            cpu_mask: AtomicCpuSet::new(CpuSet::new_empty()),
            is_complete: true,
        }
    }

    fn is_complete(&self) -> bool {
        self.is_complete
    }

    fn needs_report(&self, cpu: CpuId) -> bool {
        !self.is_complete && !self.cpu_mask.contains(cpu, Relaxed)
    }

    fn finish_grace_period(&mut self, this_cpu: CpuId) {
        self.cpu_mask.add(this_cpu, Relaxed);

        if self.cpu_mask.load(Relaxed).is_full() {
            self.is_complete = true;
        }
    }

    fn take_callbacks(&mut self) -> Callbacks {
        core::mem::take(&mut self.callbacks)
    }

    fn restart(&mut self, callbacks: Callbacks) {
        self.is_complete = false;
        self.cpu_mask.store(&CpuSet::new_empty(), Relaxed);
        self.callbacks = callbacks;
    }
}

#[cfg(ktest)]
mod test {
    use super::*;
    use core::sync::atomic::AtomicUsize;

    #[ktest]
    fn callbacks_cross_blocks_in_order_and_stay_in_their_generation() {
        let count = Arc::new(AtomicUsize::new(0));
        let mut pending = Callbacks::new();
        let n = 2 * CALLBACKS_PER_BLOCK + 1;
        for i in 0..n {
            let count = count.clone();
            enqueue(
                &mut pending,
                Box::new(move || assert_eq!(count.fetch_add(1, Relaxed), i)),
            );
        }
        assert_eq!(pending.len(), 3);
        let ready = core::mem::take(&mut pending);
        enqueue(&mut pending, Box::new(|| panic!("next grace period")));
        for callback in ready.into_iter().flatten() {
            callback();
        }
        assert_eq!(count.load(Relaxed), n);
    }
}
