// SPDX-License-Identifier: MPL-2.0

use core::{
    cell::Cell,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use spin::Once;

use super::apic::{configure_oneshot, deadline_after, program_oneshot};
use crate::{
    arch::{kernel::kvm_clock::RuntimeClock, read_tsc, trap::TrapFrame, tsc_freq},
    cpu::{CpuId, PinCurrentCpu},
    cpu_local, cpu_local_cell,
    irq::{DisabledLocalIrqGuard, disable_local},
    timer::{TIMER_FREQ, call_timer_callback_functions},
};

static ON_EVENT: Once<fn()> = Once::new();
static CPU_RUNTIME: Once<(RuntimeClock, fn())> = Once::new();
// Also read as a byte by the common user trap entry. Set once at boot.
pub(in crate::arch) static CPU_RUNTIME_ENABLED: AtomicBool = AtomicBool::new(false);

cpu_local_cell! {
    static EVENT_READY: bool = false;
}

cpu_local! {
    static TIMER: Cell<Deadlines> = Cell::new(Deadlines {
        tick: None,
        event: None,
        cpu_timer: None,
        preemption: None,
        idle: None,
        programmed: None,
        waiting: false,
    });
}

#[derive(Clone, Copy)]
struct Deadlines {
    tick: Option<u64>,
    event: Option<u64>,
    cpu_timer: Option<u64>,
    preemption: Option<u64>,
    idle: Option<u64>,
    programmed: Option<u64>,
    waiting: bool,
}

impl Deadlines {
    fn update_task_deadline(
        irq: &DisabledLocalIrqGuard,
        slot: impl FnOnce(&mut Self) -> &mut Option<u64>,
        deadline: Option<u64>,
    ) {
        let cell = TIMER.get_with(irq);
        let cell = cell.deref_target();
        let mut state = cell.get();
        let current = slot(&mut state);
        if *current == deadline {
            return;
        }
        *current = deadline;
        // The IRQ rechecks the current task's deadlines. Idle entry still
        // recomputes the exact minimum so a stale wake cannot shorten a halt.
        let keep_earlier = cpu_runtime_enabled()
            && !state.waiting
            && state
                .programmed
                .is_some_and(|armed| deadline.is_none_or(|d| armed <= d));
        if !keep_earlier {
            state.program(irq);
        }
        cell.set(state);
    }

    fn change(irq: &DisabledLocalIrqGuard, f: impl FnOnce(&mut Self)) {
        let cell = TIMER.get_with(irq);
        let cell = cell.deref_target();
        let mut state = cell.get();
        f(&mut state);
        state.program(irq);
        cell.set(state);
    }

    fn program(&mut self, irq: &DisabledLocalIrqGuard) {
        let next = self
            .tick
            .into_iter()
            .chain(self.event)
            .chain(self.cpu_timer)
            .chain(self.preemption)
            .chain(self.idle)
            .min();
        if next != self.programmed {
            program_oneshot(next, irq);
            self.programmed = next;
        }
    }
}

pub(crate) fn enable_event_timer(on_event: fn()) {
    let irq = disable_local();
    assert_eq!(irq.current_cpu(), CpuId::bsp());
    assert!(!event_timer_enabled());
    ON_EVENT.call_once(|| on_event);
    crate::timer::enable_idle_clock();
    init_event_timer_on_cpu();
}

pub(crate) fn init_event_timer_on_cpu() {
    let irq = disable_local();
    if event_timer_enabled() && !EVENT_READY.load() {
        configure_oneshot(&irq);
        EVENT_READY.store(true);
        leave_idle(&irq);
    }
}

pub(crate) fn event_timer_enabled() -> bool {
    ON_EVENT.get().is_some()
}

pub(crate) fn set_event_timer(delay: Option<Duration>) {
    let irq = disable_local();
    Deadlines::change(&irq, |state| state.event = delay.map(deadline_after));
}

pub(crate) fn enable_cpu_runtime_timer(on_event: fn()) -> bool {
    let irq = disable_local();
    if !event_timer_enabled() || crate::cpu::num_cpus() != 1 {
        return false;
    }
    assert!(CPU_RUNTIME.get().is_none());
    CPU_RUNTIME.call_once(|| (RuntimeClock::setup(), on_event));
    CPU_RUNTIME_ENABLED.store(true, Ordering::Release);
    Deadlines::change(&irq, |state| state.tick = None);
    true
}

pub(crate) fn cpu_runtime_enabled() -> bool {
    CPU_RUNTIME_ENABLED.load(Ordering::Acquire)
}

#[inline]
pub(crate) fn sample_cpu_runtime(_irq: &DisabledLocalIrqGuard) -> Option<super::RuntimeSample> {
    CPU_RUNTIME.get().map(|(clock, _)| clock.sample())
}

pub(crate) fn set_cpu_runtime_timer(delay: Option<Duration>, irq: &DisabledLocalIrqGuard) {
    Deadlines::update_task_deadline(irq, |state| &mut state.cpu_timer, delay.map(deadline_after));
}

pub(crate) fn set_preemption_deadline(deadline: Option<u64>, irq: &DisabledLocalIrqGuard) {
    Deadlines::update_task_deadline(irq, |state| &mut state.preemption, deadline);
}

pub(super) fn enter_idle(retry: Option<u64>, irq: &DisabledLocalIrqGuard) {
    Deadlines::change(irq, |state| {
        // Short remote wakeups can reuse the already armed compatibility
        // tick. If it fires in idle, handling it does not restart the tick.
        if crate::cpu::num_cpus() == 1 {
            state.tick = None;
        }
        state.waiting = true;
        state.idle = retry;
    });
}

pub(super) fn leave_idle(irq: &DisabledLocalIrqGuard) {
    Deadlines::change(irq, |state| {
        state.waiting = false;
        state.idle = None;
        if state.tick.is_none() && !cpu_runtime_enabled() {
            state.tick = Some(read_tsc() + tsc_freq() / TIMER_FREQ);
        }
    });
}

pub(super) fn handle_interrupt(trapframe: &TrapFrame) -> bool {
    if !EVENT_READY.load() {
        return false;
    }
    let irq = disable_local();
    let now = read_tsc();
    let mut tick_due = false;
    let mut event_due = false;
    let mut cpu_due = false;
    let mut preemption_due = false;
    Deadlines::change(&irq, |state| {
        // A count-mode interrupt can arrive before its TSC target. Rearm any
        // undelivered deadline, even when its absolute target has not changed.
        state.programmed = None;
        if state.tick.is_some_and(|tick| tick <= now) {
            tick_due = !state.waiting;
            state.tick = tick_due.then(|| now + tsc_freq() / TIMER_FREQ);
        }
        if state.event.is_some_and(|event| event <= now) {
            event_due = true;
            state.event = None;
        }
        if state.cpu_timer.is_some_and(|deadline| deadline <= now) {
            cpu_due = true;
            state.cpu_timer = None;
        }
        if state.preemption.is_some_and(|deadline| deadline <= now) {
            preemption_due = true;
            state.preemption = None;
        }
        if state.idle.is_some_and(|idle| idle <= now) {
            state.idle = None;
        }
    });
    if tick_due {
        call_timer_callback_functions(trapframe);
    }
    if cpu_due {
        (CPU_RUNTIME.get().unwrap().1)();
    }
    if preemption_due {
        crate::task::scheduler::check_preemption();
    }
    if event_due {
        ON_EVENT.get().unwrap()();
    }
    true
}
