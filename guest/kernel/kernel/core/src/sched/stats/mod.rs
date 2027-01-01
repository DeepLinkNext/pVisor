// SPDX-License-Identifier: MPL-2.0

pub(crate) mod loadavg;
mod scheduler_stats;

#[cfg(target_arch = "x86_64")]
pub(crate) use scheduler_stats::nr_queued_and_running;
pub(crate) use scheduler_stats::{SchedulerStats, nr_runnable, set_stats_from_scheduler};
