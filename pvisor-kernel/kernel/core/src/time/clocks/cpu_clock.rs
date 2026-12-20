// SPDX-License-Identifier: MPL-2.0

use alloc::sync::Arc;
use core::{
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Duration,
};

use ostd::{irq::DisabledLocalIrqGuard, timer::Jiffies};

use crate::time::Clock;

/// A clock used to record the CPU time for processes and threads.
pub(crate) struct CpuClock {
    nanos: AtomicU64,
}

/// A profiling clock that contains a user CPU clock and a kernel CPU clock.
///
/// These two clocks record the CPU time in user mode and kernel mode respectively.
/// Reading this clock directly returns the sum of both times.
pub(crate) struct ProfClock {
    user_clock: Arc<CpuClock>,
    kernel_clock: Arc<CpuClock>,
}

impl CpuClock {
    /// Creates a new `CpuClock`. The recorded time is initialized to 0.
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            nanos: AtomicU64::new(0),
        })
    }

    /// Adds `jiffies` to the original recorded time to update the `CpuClock`.
    pub(crate) fn add_jiffies(&self, jiffies: u64) {
        self.add_shared(Jiffies::new(jiffies).as_duration().as_nanos() as u64);
    }

    fn add_shared(&self, nanos: u64) {
        // A process clock can receive ticks concurrently on different CPUs.
        self.nanos
            .update(Relaxed, Relaxed, |v| v.saturating_add(nanos));
    }

    pub(crate) fn add_runtime(&self, nanos: u64, _irq: &DisabledLocalIrqGuard) {
        // On a single CPU the IRQ guard excludes every other clock writer.
        if ostd::cpu::num_cpus() == 1 {
            self.nanos
                .store(self.nanos.load(Relaxed).saturating_add(nanos), Relaxed);
        } else {
            self.add_shared(nanos);
        }
    }

    /// Reads the current time of this clock in [`Jiffies`].
    pub(crate) fn read_jiffies(&self) -> Jiffies {
        Jiffies::from_duration(self.read_time())
    }
}

impl Clock for CpuClock {
    fn read_time(&self) -> Duration {
        crate::time::cpu_runtime::flush();
        self.accounted_time()
    }
}

impl CpuClock {
    pub(crate) fn accounted_time(&self) -> Duration {
        Duration::from_nanos(self.nanos.load(Relaxed))
    }
}

impl ProfClock {
    /// Creates a new `ProfClock`. The recorded time is initialized to 0.
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            user_clock: CpuClock::new(),
            kernel_clock: CpuClock::new(),
        })
    }

    /// Returns a reference to the user CPU clock in this profiling clock.
    pub(crate) fn user_clock(&self) -> &Arc<CpuClock> {
        &self.user_clock
    }

    /// Returns a reference to the kernel CPU clock in this profiling clock.
    pub(crate) fn kernel_clock(&self) -> &Arc<CpuClock> {
        &self.kernel_clock
    }
}

impl Clock for ProfClock {
    fn read_time(&self) -> Duration {
        crate::time::cpu_runtime::flush();
        self.user_clock.accounted_time() + self.kernel_clock.accounted_time()
    }
}
