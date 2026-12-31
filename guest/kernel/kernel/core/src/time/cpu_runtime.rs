// SPDX-License-Identifier: MPL-2.0

use core::{cell::RefCell, time::Duration};

use ostd::{
    boot::boot_info,
    cpu::PinCurrentCpu,
    cpu_local, cpu_local_cell,
    irq::{DisabledLocalIrqGuard, disable_local},
    task::Task,
    timer,
};

use super::{TimerManager, clocks::ProfClock, cpu_time_stats::CpuTimeStatsManager};
use crate::{
    fs::cgroupfs::charge_cpu_time,
    process::{Process, posix_thread::AsPosixThread},
    thread::AsThread,
};

struct Segment {
    start: u64,
    has_timers: bool,
    dispatching: bool,
}

cpu_local_cell! {
    static USER_NS: u64 = 0;
    #[cfg(target_arch = "x86_64")]
    static USER_CYCLES: u64 = 0;
    static ARM_ON_USER_RETURN: bool = false;
}

cpu_local! {
    static CURRENT: RefCell<Option<Segment>> = RefCell::new(None);
}

pub(super) fn init() {
    if ostd::cpu::num_cpus() == 1
        && boot_info()
            .kernel_cmdline
            .split_ascii_whitespace()
            .take_while(|arg| *arg != "--")
            .any(|arg| arg == "pvisor_cpu_runtime=1")
    {
        timer::enable_cpu_runtime_timer(expire);
    }
}

fn publish(task: &Task, irq: &DisabledLocalIrqGuard) -> Option<bool> {
    let (user, kernel, has_timers) = {
        let state = CURRENT.get_with(irq);
        let mut state = state.borrow_mut();
        let segment = state.as_mut()?;
        let user = USER_NS.load();
        USER_NS.store(0);
        #[cfg(target_arch = "x86_64")]
        let (now, user) = {
            let sample = timer::sample_cpu_runtime(irq).unwrap();
            let cycles = USER_CYCLES.load();
            USER_CYCLES.store(0);
            (sample.nanos(), user + sample.cycles_to_nanos(cycles))
        };
        #[cfg(target_arch = "aarch64")]
        let now = timer::read_cpu_runtime_ns(irq).unwrap();
        let elapsed = now.saturating_sub(segment.start);
        segment.start = segment.start.max(now);
        let user = user.min(elapsed);
        (user, elapsed - user, segment.has_timers)
    };
    let stats = CpuTimeStatsManager::singleton();
    for (nanos, is_user) in [(user, true), (kernel, false)] {
        if nanos != 0 {
            stats.add_runtime(irq.current_cpu(), is_user, nanos);
        }
    }
    if let Some(thread) = task.as_posix_thread() {
        let counter = |clock: &ProfClock| {
            if user != 0 {
                clock.user_clock().add_runtime(user, irq);
            }
            if kernel != 0 {
                clock.kernel_clock().add_runtime(kernel, irq);
            }
        };
        counter(thread.prof_clock());
        if let Some(process) = thread.weak_process().upgrade() {
            counter(process.prof_clock());
            charge_cpu_time(&process, user, kernel);
        }
    }
    Some(has_timers)
}

pub(crate) fn flush() {
    if timer::cpu_runtime_enabled() {
        let irq = disable_local();
        if let Some(task) = Task::current() {
            publish(&task, &irq);
        }
    }
}

// A trap completes the interval before any handler can publish or switch tasks.
#[inline]
pub(crate) fn begin_user(
    task: &Task,
    irq: &DisabledLocalIrqGuard,
) -> impl FnOnce(ostd::user::UserRunEnd) {
    if ARM_ON_USER_RETURN.load() {
        resume_user_timer(task, irq);
    }
    #[cfg(target_arch = "aarch64")]
    let start = timer::read_cpu_runtime_ns(irq);
    move |_end| {
        #[cfg(target_arch = "x86_64")]
        if let Some(sample) = &_end.start {
            let redirected = _end.redirect_cycles;
            if let Some(cycles) = sample.elapsed_cycles(&_end, irq) {
                USER_CYCLES.add_assign(cycles);
            } else {
                // Keep the full sample out of the slow-path calling convention.
                account_interrupted_run(
                    sample
                        .nanos()
                        .saturating_add(sample.cycles_to_nanos(redirected)),
                    irq,
                );
            }
        }
        #[cfg(target_arch = "aarch64")]
        if let Some(start) = start {
            USER_NS.add_assign(
                timer::read_cpu_runtime_ns(irq)
                    .unwrap()
                    .saturating_sub(start),
            );
        }
    }
}

// Resume a virtual timer that woke early in kernel mode.
#[cold]
#[inline(never)]
fn resume_user_timer(task: &Task, irq: &DisabledLocalIrqGuard) {
    publish(task, irq);
    rearm(task, irq, false);
}

#[cfg(target_arch = "x86_64")]
#[cold]
#[inline(never)]
fn account_interrupted_run(start_ns: u64, irq: &DisabledLocalIrqGuard) {
    let now = timer::read_cpu_runtime_ns(irq).unwrap();
    USER_NS.add_assign(now.saturating_sub(start_ns));
}

pub(crate) fn switch_in(task: &Task) {
    if !timer::cpu_runtime_enabled()
        || task
            .as_thread()
            .is_some_and(|thread| thread.sched_attr().is_idle())
    {
        return;
    }
    let irq = disable_local();
    *CURRENT.get_with(&irq).borrow_mut() = Some(Segment {
        start: timer::read_cpu_runtime_ns(&irq).unwrap(),
        has_timers: false,
        dispatching: false,
    });
    if TimerManager::any_cpu_timers() {
        rearm(task, &irq, false);
    }
}

pub(crate) fn switch_out(task: &Task, irq: &DisabledLocalIrqGuard) {
    if !timer::cpu_runtime_enabled() {
        return;
    }
    if let Some(has_timers) = publish(task, irq) {
        CURRENT.get_with(irq).take();
        if has_timers {
            ARM_ON_USER_RETURN.store(false);
            timer::set_cpu_runtime_timer(None, irq);
            // The task may not run again. Dispatch timers that became due
            // just before the switch, even if the APIC IRQ is still pending.
            process_due(task);
        }
    }
}

pub(super) fn rearm_current() {
    let irq = disable_local();
    if let Some(task) = Task::current() {
        publish(&task, &irq);
        rearm(&task, &irq, false);
    }
}

fn with_managers(task: &Task, mut f: impl FnMut(&ProfClock, [&TimerManager; 2])) {
    let Some(thread) = task.as_posix_thread() else {
        return;
    };
    f(thread.prof_clock(), thread.cpu_timer_managers());
    if let Some(process) = thread.weak_process().upgrade() {
        f(process.prof_clock(), process_managers(&process));
    }
}

fn process_managers(process: &Process) -> [&TimerManager; 2] {
    let timers = process.timer_manager();
    [
        timers.prof_timer().timer_manager(),
        timers.virtual_timer().timer_manager(),
    ]
}

fn rearm(task: &Task, irq: &DisabledLocalIrqGuard, after_irq: bool) {
    let state = CURRENT.get_with(irq);
    let was_armed = {
        let state = state.borrow();
        let Some(segment) = state.as_ref() else {
            return;
        };
        if segment.dispatching {
            return;
        }
        segment.has_timers
    };
    // Use the same published interval for all four queues. Reading their
    // live clocks separately would republish the task under each heap lock.
    let mut prof_delay: Option<Duration> = None;
    let mut user_delay: Option<Duration> = None;
    with_managers(task, |clock, [prof, user]| {
        let prof = prof.next_expiration();
        let user = user.next_expiration();
        if prof.is_none() && user.is_none() {
            return;
        }
        let user_time = clock.user_clock().accounted_time();
        if let Some(expiry) = prof {
            let total = user_time + clock.kernel_clock().accounted_time();
            let delay = expiry.saturating_sub(total);
            prof_delay = Some(prof_delay.map_or(delay, |old| old.min(delay)));
        }
        if let Some(expiry) = user {
            let delay = expiry.saturating_sub(user_time);
            user_delay = Some(user_delay.map_or(delay, |old| old.min(delay)));
        }
    });
    let has_timers = prof_delay.is_some() || user_delay.is_some();
    if was_armed || has_timers {
        // Kernel time can only postpone virtual expiry. Keep an early
        // estimate, but don't repeatedly interrupt a long kernel run.
        let defer_user = after_irq
            && user_delay
                .is_some_and(|user| !user.is_zero() && prof_delay.is_none_or(|prof| user < prof));
        ARM_ON_USER_RETURN.store(defer_user);
        let delay = if defer_user {
            prof_delay
        } else {
            prof_delay.into_iter().chain(user_delay).min()
        };
        timer::set_cpu_runtime_timer(delay, irq);
        state.borrow_mut().as_mut().unwrap().has_timers = has_timers;
    }
}

fn process_due(task: &Task) {
    with_managers(task, |_, managers| {
        for manager in managers {
            manager.process_expired_timers();
        }
    });
}

fn expire() {
    let irq = disable_local();
    let Some(task) = Task::current() else {
        return;
    };
    if publish(&task, &irq).is_some() {
        let state = CURRENT.get_with(&irq);
        state.borrow_mut().as_mut().unwrap().dispatching = true;
        process_due(&task);
        state.borrow_mut().as_mut().unwrap().dispatching = false;
        rearm(&task, &irq, true);
    }
}
