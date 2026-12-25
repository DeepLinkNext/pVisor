// SPDX-License-Identifier: MPL-2.0

use aster_util::per_cpu_counter::PerCpuCounter;
use spin::Once;

pub(super) static TASK_CREATION_COUNTER: Once<PerCpuCounter> = Once::new();

/// Successful clones, including threads, across all CPUs.
pub(crate) fn collect_task_creation_count() -> usize {
    TASK_CREATION_COUNTER.get().unwrap().sum_all_cpus()
}

pub(super) fn init() {
    TASK_CREATION_COUNTER.call_once(PerCpuCounter::new);
}
