// SPDX-License-Identifier: MPL-2.0

mod nice;
mod sched_class;
mod stats;

pub(crate) use self::{
    nice::Nice,
    sched_class::{
        LinuxSchedPolicy, RealTimePolicy, RealTimePriority, SchedAttr, SchedPolicy, finish_switch,
        init, init_on_each_cpu, pull_idle, set_affinity,
    },
    stats::{loadavg, nr_queued_and_running, nr_runnable},
};

pub(crate) fn task_count() -> usize {
    crate::process::pid_table::pid_table_mut().task_count()
        + crate::thread::kernel_thread::non_idle_count()
}
