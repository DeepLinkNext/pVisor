// SPDX-License-Identifier: MPL-2.0

//! This module offers `/proc/stat` file support, which provides
//! information about kernel system statistics.
//!
//! Reference: <https://man7.org/linux/man-pages/man5/proc_stat.5.html>

use aster_softirq::{
    iter_irq_counts_across_all_cpus, iter_softirq_counts_across_all_cpus, softirq_id::*,
};
use aster_util::printer::VmPrinter;
use ostd::util::id_set::Id;

use crate::{
    fs::{
        file::mkmod,
        procfs::template::{ProcFile, ProcFileOps},
        vfs::inode::Inode,
    },
    prelude::*,
    process::collect_task_creation_count,
    sched::nr_runnable,
    thread::collect_context_switch_count,
    time::{
        START_TIME, SystemTime,
        cpu_time_stats::{CpuTimeStats, CpuTimeStatsManager},
        user_ticks,
    },
};

/// Represents the inode at `/proc/stat`.
pub(super) struct StatFileOps;

impl StatFileOps {
    pub(super) fn new_inode(parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        // Reference:
        // <https://elixir.bootlin.com/linux/v6.16.5/source/fs/proc/stat.c#L213>
        // <https://elixir.bootlin.com/linux/v6.16.5/source/fs/proc/generic.c#L549-L550>
        ProcFile::new(Self, parent, mkmod!(a + r))
    }

    fn print_cpu_times(printer: &mut VmPrinter, stats: CpuTimeStats) -> Result<()> {
        writeln!(
            printer,
            " {} {} {} {} {} {} {} {} {} {}",
            user_ticks(stats.user.as_duration()),
            user_ticks(stats.nice.as_duration()),
            user_ticks(stats.system.as_duration()),
            user_ticks(stats.idle.as_duration()),
            user_ticks(stats.iowait.as_duration()),
            user_ticks(stats.irq.as_duration()),
            user_ticks(stats.softirq.as_duration()),
            user_ticks(stats.steal.as_duration()),
            user_ticks(stats.guest.as_duration()),
            user_ticks(stats.guest_nice.as_duration())
        )?;
        Ok(())
    }

    fn print_stats(printer: &mut VmPrinter) -> Result<()> {
        let stats_manager = CpuTimeStatsManager::singleton();
        write!(printer, "cpu")?;
        Self::print_cpu_times(printer, stats_manager.collect_stats_on_all_cpus())?;
        for cpu_id in ostd::cpu::all_cpus() {
            write!(printer, "cpu{}", cpu_id.as_usize())?;
            Self::print_cpu_times(printer, stats_manager.collect_stats_on_cpu(cpu_id))?;
        }

        // IRQ statistics: the total count followed by per-IRQ counts
        let irq_stats = iter_irq_counts_across_all_cpus();
        let mut total_irqs = 0usize;
        let mut irq_counts = Vec::new();
        for count in irq_stats {
            total_irqs += count;
            irq_counts.push(count);
        }
        write!(printer, "intr {}", total_irqs)?;
        for count in irq_counts {
            write!(printer, " {}", count)?;
        }

        writeln!(printer)?;

        // Context switch count
        let context_switches: usize = collect_context_switch_count();
        writeln!(printer, "ctxt {}", context_switches)?;

        // Boot time (seconds since UNIX epoch)
        if let Some(start_time) = START_TIME.get() {
            let boot_time = start_time
                .duration_since(&SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            writeln!(printer, "btime {}", boot_time)?;
        } else {
            writeln!(printer, "btime {}", 0)?;
        }

        // Linux's "processes" field includes thread creation.
        writeln!(printer, "processes {}", collect_task_creation_count())?;

        // Running and blocked processes
        writeln!(printer, "procs_running {}", nr_runnable())?;

        // TODO: Blocked processes
        writeln!(printer, "procs_blocked {}", 0)?;

        // Softirq statistics
        let softirq_stats = iter_softirq_counts_across_all_cpus();
        let softirq_stats: Vec<usize> = softirq_stats.collect();
        let total_softirqs: usize = softirq_stats.iter().sum();

        // We only have 5 defined softirq types; the rest are reserved.
        // Fill in zeros for the reserved types to match the expected output format.
        writeln!(
            printer,
            "softirq {} {} {} {} {} {} {} {} {} {} {}",
            total_softirqs,
            softirq_stats[TASKLESS_URGENT_SOFTIRQ_ID as usize], // TASKLESS_URGENT
            softirq_stats[TIMER_SOFTIRQ_ID as usize],           // TIMER
            softirq_stats[TASKLESS_SOFTIRQ_ID as usize],        // TASKLESS
            softirq_stats[NETWORK_TX_SOFTIRQ_ID as usize],      // NETWORK_TX
            softirq_stats[NETWORK_RX_SOFTIRQ_ID as usize],      // NETWORK_RX
            0usize,                                             // Reserved
            0usize,                                             // Reserved
            0usize,                                             // Reserved
            0usize,                                             // Reserved
            0usize,                                             // Reserved
        )?;

        super::super::copy_stats::print(printer)?;
        for cpu in ostd::cpu::all_cpus() {
            if let Some(writes) = ostd::timer::tsc_deadline_writes(cpu) {
                writeln!(
                    printer,
                    "pvisor_tsc_deadline_writes {} {}",
                    cpu.as_usize(),
                    writes
                )?;
            }
        }
        Ok(())
    }
}

impl ProcFileOps for StatFileOps {
    fn read_at(&self, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        let mut printer = VmPrinter::new_skip(writer, offset);

        Self::print_stats(&mut printer)?;

        Ok(printer.bytes_written())
    }
}
