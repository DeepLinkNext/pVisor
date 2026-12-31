// SPDX-License-Identifier: MPL-2.0

//! Completely Fair Scheduler (CFS).

#![warn(unused)]

use alloc::{boxed::Box, sync::Arc, vec::Vec};
use core::{
    fmt,
    ops::Bound,
    sync::atomic::{AtomicU8, AtomicU32, Ordering},
};

use ostd::{
    arch::read_tsc as sched_clock,
    cpu::{CpuId, CpuSet, PinCurrentCpu, all_cpus},
    irq::disable_local,
    sync::{LocalIrqDisabled, SpinLock, SpinLockGuard, Waiter, Waker},
    task::{
        AtomicCpuId, Task,
        scheduler::{
            EnqueueFlags, LocalRunQueue, Scheduler, UpdateFlags, enable_preemption_on_cpu,
            info::CommonSchedInfo, inject_scheduler,
        },
    },
    util::id_set::Id,
};

use super::{
    nice::Nice,
    stats::{SchedulerStats, set_stats_from_scheduler},
};
use crate::{
    process::posix_thread::AsPosixThread,
    thread::{AsThread, Thread},
};

mod policy;
mod time;

mod fair;
mod idle;
mod real_time;
mod stop;

use self::policy::{SchedPolicyKind, SchedPolicyState};
pub(crate) use self::{
    policy::{LinuxSchedPolicy, SchedPolicy},
    real_time::{RealTimePolicy, RealTimePriority},
};

type SchedEntity = (Arc<Task>, Arc<Thread>);

static SCHEDULER: spin::Once<ClassScheduler> = spin::Once::new();

pub(crate) fn init() {
    let scheduler = SCHEDULER.call_once(ClassScheduler::new);

    // Inject the scheduler into the ostd for actual scheduling work.
    inject_scheduler(scheduler);

    // Set the scheduler into the system for statistics.
    // We set this after injecting the scheduler into ostd,
    // so that the loadavg statistics are updated after the scheduler is used.
    set_stats_from_scheduler(scheduler);
}

pub(crate) fn init_on_each_cpu() {
    #[cfg(target_arch = "x86_64")]
    if ostd::timer::event_timer_enabled() {
        return;
    }
    enable_preemption_on_cpu();
}

/// Represents the middle layer between scheduling classes and generic scheduler
/// traits. It consists of all the sets of run queues for CPU cores. Other global
/// information may also be stored here.
pub(crate) struct ClassScheduler {
    /// The per-CPU runqueues.
    ///
    /// We use the `LocalIrqDisabled` marker for this spinlock to ensure local IRQs are always disabled,
    /// preventing potential deadlocks due to the fact that
    /// the runqueues may be accessed in both the task and interrupt context (L1 and L2).
    rqs: Box<[SpinLock<PerCpuClassRqSet, LocalIrqDisabled>]>,
    // Placement hints only. Queue membership is always decided under the runqueue lock.
    loads: Box<[CpuLoad]>,
    last_chosen_cpu: AtomicCpuId,
}

// Independent CPUs publish load changes on the context-switch path.
#[repr(align(64))]
struct CpuLoad(AtomicU32);

/// Represents the run queue for each CPU core. It stores a list of run queues for
/// scheduling classes in its corresponding CPU core. The current task of this CPU
/// core is also stored in this structure.
struct PerCpuClassRqSet {
    stop: stop::StopClassRq,
    real_time: real_time::RealTimeClassRq,
    fair: fair::FairClassRq,
    idle: idle::IdleClassRq,
    current: Option<(SchedEntity, CurrentRuntime)>,
}

/// Stores the runtime information of the current task.
///
/// This is used to calculate the time slice of the current task.
///
/// This struct is independent of the current `Arc<Task>` instead encapsulating the
/// task, because the scheduling class implementations use `CurrentRuntime` and
/// `SchedAttr` only.
struct CurrentRuntime {
    start: u64,
    delta: u64,
    period_delta: u64,
}

impl CurrentRuntime {
    fn new() -> Self {
        CurrentRuntime {
            start: sched_clock(),
            delta: 0,
            period_delta: 0,
        }
    }

    fn update(&mut self) {
        let now = sched_clock();
        self.delta = now - core::mem::replace(&mut self.start, now);
        self.period_delta += self.delta;
    }
}

/// The run queue for scheduling classes (the main trait). Scheduling classes
/// should implement this trait to function as expected.
trait SchedClassRq: Send + fmt::Debug {
    /// Enqueues a task into the run queue.
    fn enqueue(&mut self, task: Arc<Task>, flags: Option<EnqueueFlags>);

    /// Returns the number of threads in the run queue.
    fn len(&self) -> usize;

    /// Checks if the run queue is empty.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Picks the next task for running.
    fn pick_next(&mut self) -> Option<Arc<Task>>;

    /// Update the information of the current task.
    ///
    /// The return value of this method indicates whether there is another task
    /// **in this run queue** to replace the current one.
    fn update_current(&mut self, rt: &CurrentRuntime, attr: &SchedAttr, flags: UpdateFlags)
    -> bool;
}

/// The scheduling attribute for a thread.
///
/// This is used to store the scheduling policy and runtime parameters for each
/// scheduling class.
#[derive(Debug)]
pub(crate) struct SchedAttr {
    // Lock order: placement, then one run queue. Never wait for placement under a run queue.
    placement: SpinLock<Placement, LocalIrqDisabled>,
    dispatch: AtomicU8,
    policy: SchedPolicyState,
    last_cpu: AtomicCpuId,
    real_time: real_time::RealTimeAttr,
    fair: fair::FairAttr,
}

#[derive(Default)]
struct Placement {
    reset_on_fork: bool,
    migration_waiters: Vec<Arc<Waker>>,
}

impl fmt::Debug for Placement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Placement")
            .field("reset_on_fork", &self.reset_on_fork)
            .field("migration_waiters", &self.migration_waiters.len())
            .finish()
    }
}

// A task can already be queued while its old CPU still owns the kernel stack.
const OFF_CPU: u8 = 0;
const DISPATCHED: u8 = 1;
const MOVE_AFTER_SWITCH: u8 = 2;

impl SchedAttr {
    /// Constructs a new `SchedAttr` with the given scheduling policy.
    pub(crate) fn new(policy: SchedPolicy) -> Self {
        Self {
            placement: SpinLock::new(Placement::default()),
            dispatch: AtomicU8::new(OFF_CPU),
            policy: SchedPolicyState::new(policy),
            last_cpu: AtomicCpuId::default(),
            real_time: {
                let (prio, policy) = match policy {
                    SchedPolicy::RealTime {
                        rt_prio, rt_policy, ..
                    } => (rt_prio.get(), rt_policy),
                    _ => (RealTimePriority::MAX.get(), Default::default()),
                };
                real_time::RealTimeAttr::new(prio, policy)
            },
            fair: fair::FairAttr::new(policy),
        }
    }

    /// Retrieves the current scheduling policy of the thread.
    pub(crate) fn policy(&self) -> SchedPolicy {
        self.policy.get()
    }

    fn policy_kind(&self) -> SchedPolicyKind {
        self.policy.kind()
    }

    pub(crate) fn is_idle(&self) -> bool {
        self.policy_kind() == SchedPolicyKind::Idle
    }

    pub(crate) fn user_policy(&self) -> (SchedPolicy, bool) {
        let placement = self.placement.lock();
        (self.policy(), placement.reset_on_fork)
    }

    pub(crate) fn child_policy(&self) -> SchedPolicy {
        let (mut policy, reset) = self.user_policy();
        if reset {
            if matches!(policy, SchedPolicy::RealTime { .. }) {
                return SchedPolicy::default();
            }
            if policy.nice() < Nice::default() {
                policy.set_nice(Nice::default());
            }
        }
        policy
    }

    pub(crate) fn update_policy<T>(&self, f: impl FnOnce(&mut SchedPolicy) -> T) -> T {
        self.update_user_policy(|policy, _| f(policy))
    }

    pub(crate) fn update_user_policy<T>(
        &self,
        f: impl FnOnce(&mut SchedPolicy, &mut bool) -> T,
    ) -> T {
        let mut placement = self.placement.lock();
        let old = self.policy();
        let mut new = old;
        let result = f(&mut new, &mut placement.reset_on_fork);
        if new == old {
            return result;
        }
        // Inactive nice changes must not move a FIFO/RR task to the back of its queue.
        if matches!(old, SchedPolicy::RealTime { .. } | SchedPolicy::UserIdle(_)) {
            let mut renamed = old;
            renamed.set_nice(new.nice());
            if renamed == new {
                self.policy.set(new, |_| {});
                return result;
            }
        }
        let apply = || {
            self.policy.set(new, |policy| match policy {
                SchedPolicy::RealTime {
                    rt_prio, rt_policy, ..
                } => {
                    self.real_time.update(rt_prio.get(), rt_policy);
                }
                SchedPolicy::Fair(_) | SchedPolicy::UserIdle(_) => self.fair.update(policy),
                _ => {}
            })
        };
        let Some(cpu) = self.last_cpu() else {
            apply();
            return result;
        };
        let scheduler = SCHEDULER.get().unwrap();
        let mut rq = scheduler.rqs[cpu.as_usize()].lock();
        let current = rq
            .current
            .as_ref()
            .is_some_and(|((_, thread), _)| core::ptr::eq(thread.sched_attr(), self));
        if current || (rq.fair.is_empty() && new.kind() == SchedPolicyKind::Fair) {
            // Charge the elapsed interval at the old weight before changing class.
            let _ = rq.update_current(UpdateFlags::Tick);
        }
        let queued = if current { None } else { rq.remove(self) };
        apply();
        if let Some(entity) = queued {
            rq.enqueue_entity(entity, None);
        } else if !current {
            return result;
        }
        drop(rq);
        drop(placement);
        refresh_preemption_on(cpu);
        result
    }

    pub(crate) fn last_cpu(&self) -> Option<CpuId> {
        self.last_cpu.get()
    }

    fn set_last_cpu(&self, cpu_id: CpuId) {
        self.last_cpu.set_anyway(cpu_id);
    }
}

fn refresh_preemption_on(cpu: CpuId) {
    use ostd::task::scheduler::check_preemption;

    let irq = disable_local();
    if irq.current_cpu() == cpu {
        check_preemption();
    } else {
        ostd::smp::inter_processor_call(&cpu.into(), check_preemption);
    }
}

impl Scheduler for ClassScheduler {
    fn enqueue(&self, task: Arc<Task>, flags: EnqueueFlags) -> Option<CpuId> {
        let thread = task.as_thread()?.clone();
        let attr = thread.sched_attr();
        let _placement = attr.placement.lock();
        if let Some(owner) = task.cpu().get() {
            // Serialize the wake with park_current's check-and-dequeue.
            let _owner = self.rqs[owner.as_usize()].lock();
            if task.cpu().get().is_some() {
                return None;
            }
        }
        let cpu = self.select_cpu(&thread, flags);
        let lag = attr
            .last_cpu()
            .filter(|old| *old != cpu)
            .map(|old| self.rqs[old.as_usize()].lock().fair.lag(attr));
        let mut rq = self.rqs[cpu.as_usize()].lock();
        task.cpu().set_anyway(cpu);

        // Placement pins the incoming policy; the runqueue lock pins the current
        // task's class and weight. Inactive nice changes cannot affect either.
        let kind = attr.policy_kind();
        // Background kernel workers stay behind an equal-weight running task.
        let wake_preempts = flags == EnqueueFlags::Wake && thread.as_posix_thread().is_some();
        let should_preempt = rq
            .current
            .as_ref()
            .is_none_or(|((_, rq_current_thread), rt)| {
                let current = rq_current_thread.sched_attr();
                if kind == SchedPolicyKind::Fair && current.policy_kind() == SchedPolicyKind::Fair {
                    if wake_preempts {
                        let elapsed = sched_clock().saturating_sub(rt.start);
                        attr.fair.wakeup_preempts(&current.fair, elapsed)
                    } else {
                        attr.fair.preempts(&current.fair)
                    }
                } else {
                    attr.policy().preempts(current.policy())
                }
            });

        thread.sched_attr().set_last_cpu(cpu);

        #[cfg(target_arch = "x86_64")]
        if ostd::timer::event_timer_enabled()
            && rq.fair.is_empty()
            && kind == SchedPolicyKind::Fair
            && rq.current.as_ref().is_some_and(|((_, current), _)| {
                current.sched_attr().policy_kind() == SchedPolicyKind::Fair
            })
        {
            // Update min_vruntime before admitting the first contender.
            let _ = rq.update_current(UpdateFlags::Tick);
        }
        if let Some(lag) = lag {
            rq.fair.restore_lag(attr, lag);
        }
        // Only the first local contender can request an equal-priority handoff.
        // Leave selection to the normal scheduler, including any intervening wake.
        let should_preempt = should_preempt
            || (flags == EnqueueFlags::Wake
                && kind == SchedPolicyKind::Fair
                && lag.is_none()
                && cpu == CpuId::current_racy()
                && attr.dispatch.load(Ordering::Acquire) == OFF_CPU
                && rq.can_handoff_to(&thread));
        rq.enqueue_task(task, kind, Some(flags));
        self.publish_load(cpu, &rq);
        if crate::syscall::fs_trace::enabled()
            && flags == EnqueueFlags::Wake
            && let Some(posix) = thread.as_posix_thread()
        {
            crate::syscall::fs_trace::wake(posix.tid(), cpu);
        }

        #[cfg(target_arch = "x86_64")]
        if ostd::timer::event_timer_enabled() && !should_preempt {
            let irq = disable_local();
            if irq.current_cpu() == cpu {
                rq.arm_preemption(&irq);
            } else {
                // Do not program the sender's APIC for a remote contender.
                drop(rq);
                refresh_preemption_on(cpu);
            }
        }

        should_preempt.then_some(cpu)
    }

    fn mut_local_rq_with(&self, f: &mut dyn FnMut(&mut dyn LocalRunQueue)) {
        let guard = disable_local();
        let mut lock = self.rqs[guard.current_cpu().as_usize()].lock();
        f(&mut *lock);
        self.publish_load(guard.current_cpu(), &lock);
        #[cfg(target_arch = "x86_64")]
        if ostd::timer::event_timer_enabled() {
            lock.arm_preemption(&guard);
        }
    }

    fn local_rq_with(&self, f: &mut dyn FnMut(&dyn LocalRunQueue)) {
        let guard = disable_local();
        f(&*self.rqs[guard.current_cpu().as_usize()].lock())
    }
}

impl ClassScheduler {
    pub(crate) fn new() -> Self {
        let class_rq = |cpu| {
            SpinLock::new(PerCpuClassRqSet {
                stop: stop::StopClassRq::new(),
                real_time: real_time::RealTimeClassRq::new(cpu),
                fair: fair::FairClassRq::new(cpu),
                idle: idle::IdleClassRq::new(),
                current: None,
            })
        };
        ClassScheduler {
            rqs: all_cpus().map(class_rq).collect(),
            loads: all_cpus().map(|_| CpuLoad(AtomicU32::new(0))).collect(),
            last_chosen_cpu: AtomicCpuId::default(),
        }
    }

    fn publish_load(&self, cpu: CpuId, rq: &PerCpuClassRqSet) {
        if self.loads.len() == 1 {
            return;
        }
        let PerCpuLoadStats { queue_len, is_idle } = rq.load_stats();
        let load = queue_len + u32::from(!is_idle);
        let hint = &self.loads[cpu.as_usize()].0;
        if hint.load(Ordering::Relaxed) != load {
            hint.store(load, Ordering::Relaxed);
        }
    }

    fn select_cpu(&self, thread: &Thread, flags: EnqueueFlags) -> CpuId {
        if self.loads.len() == 1 {
            return CpuId::bsp();
        }
        let attr = thread.sched_attr();
        if let Some(last) = attr.last_cpu() {
            debug_assert!(flags == EnqueueFlags::Wake);
            // A wake racing a context save must stay on the old CPU until finish_switch.
            if attr.dispatch.load(Ordering::Acquire) != OFF_CPU {
                return last;
            }
            if thread
                .atomic_cpu_affinity()
                .contains(last, Ordering::Relaxed)
            {
                if self.loads[last.as_usize()].0.load(Ordering::Relaxed) == 0
                    || attr.policy_kind() != SchedPolicyKind::Fair
                    || thread.as_posix_thread().is_none()
                {
                    return last;
                }
                let affinity = thread.atomic_cpu_affinity().load(Ordering::Relaxed);
                return Self::cycle_after(last, &affinity)
                    .find(|cpu| self.loads[cpu.as_usize()].0.load(Ordering::Relaxed) == 0)
                    .unwrap_or(last);
            }
        }
        let affinity = thread.atomic_cpu_affinity().load(Ordering::Relaxed);
        self.choose_allowed(&affinity)
    }

    fn choose_allowed(&self, affinity: &CpuSet) -> CpuId {
        let load = |cpu: CpuId| self.loads[cpu.as_usize()].0.load(Ordering::Relaxed);
        let selected = match self.last_chosen_cpu.get() {
            Some(cpu) => least_loaded(Self::cycle_after(cpu, affinity), load),
            None => least_loaded(affinity.iter(), load),
        }
        .unwrap_or_else(|| disable_local().current_cpu());
        self.last_chosen_cpu.set_anyway(selected);
        selected
    }

    // The caller holds the task's placement lock. The task stays claimed
    // throughout the transfer, so a concurrent wake cannot enqueue a duplicate.
    fn move_queued(
        &self,
        attr: &SchedAttr,
        from: CpuId,
        to: CpuId,
        mut source: SpinLockGuard<'_, PerCpuClassRqSet, LocalIrqDisabled>,
    ) -> bool {
        debug_assert_eq!(attr.dispatch.load(Ordering::Acquire), OFF_CPU);
        debug_assert_ne!(from, to);
        let Some(entity) = source.remove(attr) else {
            return false;
        };
        let lag = source.fair.lag(attr);
        self.publish_load(from, &source);
        drop(source);

        let mut target = self.rqs[to.as_usize()].lock();
        if target.fair.is_empty() && attr.policy_kind() == SchedPolicyKind::Fair {
            let _ = target.update_current(UpdateFlags::Tick);
        }
        target.fair.restore_lag(attr, lag);
        entity.0.cpu().set_anyway(to);
        attr.set_last_cpu(to);
        target.enqueue_entity(entity, None);
        self.publish_load(to, &target);
        true
    }

    /// Returns a cycling iterator over the CPUs in the [`CpuSet`], starting *after*
    /// the given [`CpuId`].
    ///
    /// The iteration order is ascending up to the wrapping point, after which it
    /// continues from the first CPU in the set in ascending order again.
    ///
    /// If the given [`CpuId`] is in the set, it will be the last element yielded.
    fn cycle_after(cpu: CpuId, cpu_set: &CpuSet) -> impl Iterator<Item = CpuId> + '_ {
        cpu_set
            .iter_in((Bound::Excluded(cpu), Bound::Unbounded))
            .chain(cpu_set.iter_in(..=cpu))
    }
}

/// Apply a mask under the same serialization as wakeup and policy changes.
pub(crate) fn set_affinity(thread: &Thread, affinity: &CpuSet) {
    let scheduler = SCHEDULER.get().unwrap();
    let attr = thread.sched_attr();
    let mut placement = attr.placement.lock();
    thread
        .atomic_cpu_affinity()
        .store(affinity, Ordering::Relaxed);
    let Some(from) = attr.last_cpu().filter(|cpu| !affinity.contains(*cpu)) else {
        return;
    };
    let source = scheduler.rqs[from.as_usize()].lock();
    match attr.dispatch.compare_exchange(
        DISPATCHED,
        MOVE_AFTER_SWITCH,
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        Err(OFF_CPU) => {
            let to = scheduler.choose_allowed(affinity);
            let moved = scheduler.move_queued(attr, from, to, source);
            drop(placement);
            if moved {
                refresh_preemption_on(from);
                refresh_preemption_on(to);
            }
        }
        _ => {
            drop(source);
            if Thread::current().is_some_and(|current| core::ptr::eq(&*current, thread)) {
                drop(placement);
                Thread::yield_now();
            } else {
                // Join this handoff before finish_switch can commit the placement.
                let (waiter, waker) = Waiter::new_pair();
                placement.migration_waiters.push(waker);
                drop(placement);
                refresh_preemption_on(from);
                waiter.wait();
            }
        }
    }
}

/// OSTD has released the old context. A sleeping task is placed on its next wake.
pub(crate) fn finish_switch(thread: &Thread) {
    let attr = thread.sched_attr();
    if attr
        .dispatch
        .compare_exchange(DISPATCHED, OFF_CPU, Ordering::AcqRel, Ordering::Acquire)
        != Err(MOVE_AFTER_SWITCH)
    {
        return;
    }
    let scheduler = SCHEDULER.get().unwrap();
    let mut placement = attr.placement.lock();
    attr.dispatch.store(OFF_CPU, Ordering::Release);
    let from = CpuId::current_racy();
    let mut target = None;
    if attr.last_cpu() == Some(from) {
        let affinity = thread.atomic_cpu_affinity().load(Ordering::Relaxed);
        if !affinity.contains(from) {
            let to = scheduler.choose_allowed(&affinity);
            let source = scheduler.rqs[from.as_usize()].lock();
            if scheduler.move_queued(attr, from, to, source) {
                target = Some(to);
            }
        }
    }
    let waiters = core::mem::take(&mut placement.migration_waiters);
    drop(placement);
    if let Some(to) = target {
        refresh_preemption_on(to);
    }
    for waker in waiters {
        waker.wake_up();
    }
}

fn can_pull(thread: &Thread, cpu: CpuId) -> bool {
    let attr = thread.sched_attr();
    attr.policy_kind() == SchedPolicyKind::Fair
        && attr.dispatch.load(Ordering::Acquire) == OFF_CPU
        && thread
            .atomic_cpu_affinity()
            .contains(cpu, Ordering::Relaxed)
        && thread.as_posix_thread().is_some()
}

/// Pull at most one queued user task before entering idle, without a periodic tick.
pub(crate) fn pull_idle() {
    if ostd::cpu::num_cpus() == 1 || Task::need_yield() {
        return;
    }
    let scheduler = SCHEDULER.get().unwrap();
    let to = CpuId::current_racy();
    for from in all_cpus() {
        if from == to || scheduler.loads[from.as_usize()].0.load(Ordering::Relaxed) < 2 {
            continue;
        }
        let Some(source) = scheduler.rqs[from.as_usize()].try_lock() else {
            continue;
        };
        let candidate = source.fair.candidate(to);
        drop(source);
        let Some(task) = candidate else { continue };
        let thread = task.as_thread().unwrap();
        let attr = thread.sched_attr();
        let Some(placement) = attr.placement.try_lock() else {
            continue;
        };
        let source = scheduler.rqs[from.as_usize()].lock();
        if attr.last_cpu() != Some(from)
            || !can_pull(thread, to)
            || scheduler.loads[from.as_usize()].0.load(Ordering::Relaxed) < 2
            || scheduler.loads[to.as_usize()].0.load(Ordering::Relaxed) != 0
        {
            continue;
        }
        let moved = scheduler.move_queued(attr, from, to, source);
        drop(placement);
        if moved {
            refresh_preemption_on(from);
            refresh_preemption_on(to);
            return;
        }
    }
}

fn least_loaded<T: Copy>(
    candidates: impl Iterator<Item = T>,
    load: impl Fn(T) -> u32,
) -> Option<T> {
    let mut best = None;
    for candidate in candidates {
        let value = load(candidate);
        if value == 0 {
            return Some(candidate);
        }
        if best.is_none_or(|(_, minimum)| value < minimum) {
            best = Some((candidate, value));
        }
    }
    best.map(|(cpu, _)| cpu)
}

#[cfg(ktest)]
mod placement_tests {
    use ostd::prelude::ktest;

    use super::least_loaded;

    #[ktest]
    fn skip_busy_cpus_and_stop_at_first_idle() {
        let loads = [1, 2, 0];
        assert_eq!(least_loaded(0..4, |cpu| loads[cpu]), Some(2));
    }

    #[ktest]
    fn preserve_affinity_order_on_busy_ties() {
        let loads = [0, 1, 2, 1];
        assert_eq!(
            least_loaded([2, 3, 1].into_iter(), |cpu| loads[cpu]),
            Some(3)
        );
    }
}

impl PerCpuClassRqSet {
    fn can_handoff_to(&self, peer: &Thread) -> bool {
        if !self.fair.is_empty() || !self.real_time.is_empty() || !self.stop.is_empty() {
            return false;
        }
        let Some(((_, current), _)) = &self.current else {
            return false;
        };
        let attr = current.sched_attr();
        attr.policy_kind() == SchedPolicyKind::Fair
            && peer.sched_attr().fair.eligible_for_handoff(&attr.fair)
            && peer
                .as_posix_thread()
                .zip(current.as_posix_thread())
                .is_some_and(|(a, b)| a.weak_process().ptr_eq(b.weak_process()))
    }

    fn remove(&mut self, attr: &SchedAttr) -> Option<SchedEntity> {
        let task = match attr.policy_kind() {
            SchedPolicyKind::Fair => self.fair.remove(attr),
            SchedPolicyKind::RealTime => self.real_time.remove(attr),
            _ => None,
        }?;
        let thread = task.as_thread().unwrap().clone();
        Some((task, thread))
    }

    #[cfg(target_arch = "x86_64")]
    fn arm_preemption(&self, irq: &ostd::irq::DisabledLocalIrqGuard) {
        let deadline = if (self.fair.is_empty()
            && self.real_time.is_empty()
            && self.stop.is_empty())
            || Task::need_yield()
        {
            None
        } else {
            self.current.as_ref().and_then(|((_, thread), rt)| {
                let attr = thread.sched_attr();
                let delay = match attr.policy_kind() {
                    SchedPolicyKind::Stop => None,
                    SchedPolicyKind::RealTime if self.stop.is_empty() => {
                        self.real_time.preemption_delay(rt, attr)
                    }
                    SchedPolicyKind::Fair if self.stop.is_empty() && self.real_time.is_empty() => {
                        self.fair.preemption_delay(rt, attr)
                    }
                    _ => Some(0),
                };
                delay.map(|cycles| rt.start.saturating_add(cycles))
            })
        };
        ostd::task::scheduler::set_preemption_deadline(deadline, irq);
    }

    fn pick_next_entity(&mut self) -> Option<SchedEntity> {
        (self.stop.pick_next())
            .or_else(|| self.real_time.pick_next())
            .or_else(|| self.fair.pick_next())
            .or_else(|| self.idle.pick_next())
            .and_then(|task| {
                let thread = task.as_thread()?.clone();
                Some((task, thread))
            })
    }

    fn enqueue_entity(&mut self, (task, thread): SchedEntity, flags: Option<EnqueueFlags>) {
        self.enqueue_task(task, thread.sched_attr().policy_kind(), flags);
    }

    fn enqueue_task(
        &mut self,
        task: Arc<Task>,
        kind: SchedPolicyKind,
        flags: Option<EnqueueFlags>,
    ) {
        match kind {
            SchedPolicyKind::Stop => self.stop.enqueue(task, flags),
            SchedPolicyKind::RealTime => self.real_time.enqueue(task, flags),
            SchedPolicyKind::Fair => self.fair.enqueue(task, flags),
            SchedPolicyKind::Idle => self.idle.enqueue(task, flags),
        }
    }

    fn load_stats(&self) -> PerCpuLoadStats {
        let queue_len = (self.stop.len() + self.real_time.len() + self.fair.len()) as u32;
        let is_idle = match &self.current {
            Some(((_, thread), _)) => thread.sched_attr().policy_kind() == SchedPolicyKind::Idle,
            None => true,
        };
        PerCpuLoadStats { queue_len, is_idle }
    }
}

impl LocalRunQueue for PerCpuClassRqSet {
    fn current(&self) -> Option<&Arc<Task>> {
        self.current.as_ref().map(|((task, _), _)| task)
    }

    fn try_pick_next(&mut self) -> Option<&Arc<Task>> {
        // A remote migration or policy change can invalidate a pending preemption.
        if let Some(((_, current), _)) = &self.current {
            let attr = current.sched_attr();
            if attr.dispatch.load(Ordering::Relaxed) != MOVE_AFTER_SWITCH
                && self.stop.is_empty()
                && match attr.policy_kind() {
                    SchedPolicyKind::RealTime => !self.real_time.can_yield(attr),
                    SchedPolicyKind::Fair => self.real_time.is_empty() && self.fair.is_empty(),
                    _ => false,
                }
            {
                return None;
            }
        }
        #[cfg(target_arch = "x86_64")]
        if ostd::timer::event_timer_enabled() {
            let _ = self.update_current(UpdateFlags::Tick);
        }
        self.pick_next_entity().and_then(|next| {
            // We guarantee that a task can appear at once in a `PerCpuClassRqSet`. So, the `next` cannot be the same
            // as the current task here.
            if let Some(((task, thread), _)) = self.current.take() {
                // Higher-priority preemption preserves the interrupted task's FIFO position.
                let attr = thread.sched_attr();
                if attr.policy_kind() == SchedPolicyKind::RealTime
                    && next.1.sched_attr().policy().preempts(attr.policy())
                {
                    self.real_time.enqueue_rt(task, true);
                } else {
                    self.enqueue_entity((task, thread), None);
                }
            }
            if ostd::cpu::num_cpus() > 1 {
                next.1
                    .sched_attr()
                    .dispatch
                    .store(DISPATCHED, Ordering::Release);
            }
            self.current = Some((next, CurrentRuntime::new()));
            self.current.as_ref().map(|((task, _), _)| task)
        })
    }

    fn update_current(&mut self, flags: UpdateFlags) -> bool {
        let (should_preempt, mut lookahead) = if let Some(((task, cur), rt)) = &mut self.current {
            // Only sleep reopens the CPU claim. A wake already in flight must
            // fail both enqueue attempts after the final dequeue.
            if flags == UpdateFlags::Wait {
                task.cpu().set_to_none();
            }
            rt.update();
            let attr = &cur.sched_attr();

            match attr.policy_kind() {
                SchedPolicyKind::Stop => (self.stop.update_current(rt, attr, flags), 0),
                SchedPolicyKind::RealTime => (self.real_time.update_current(rt, attr, flags), 1),
                SchedPolicyKind::Fair => (self.fair.update_current(rt, attr, flags), 2),
                SchedPolicyKind::Idle => (self.idle.update_current(rt, attr, flags), 3),
            }
        } else {
            (false, 4)
        };

        if matches!(flags, UpdateFlags::Wait | UpdateFlags::Exit) {
            lookahead = 4;
        }

        let migrating = self.current.as_ref().is_some_and(|((_, thread), _)| {
            thread.sched_attr().dispatch.load(Ordering::Relaxed) == MOVE_AFTER_SWITCH
        });
        should_preempt
            || migrating
            || (lookahead >= 1 && !self.stop.is_empty())
            || (lookahead >= 2 && !self.real_time.is_empty())
            || (lookahead >= 3 && !self.fair.is_empty())
            || (lookahead >= 4 && !self.idle.is_empty())
    }

    fn dequeue_current(&mut self) -> Option<Arc<Task>> {
        self.current.take().map(|((task, _), _)| task)
    }
}

/// Holds per-CPU load information.
struct PerCpuLoadStats {
    /// The length of the run queue (excluding the idle task).
    queue_len: u32,
    /// If the CPU is currently idle.
    ///
    /// A CPU is said to be idle when it is running the idle task, or it is not
    /// running any task at all. The latter case is very unlikely to happen
    /// (almost a bug if it happens) as the idle task should always be runnable.
    is_idle: bool,
}

impl SchedulerStats for ClassScheduler {
    fn nr_queued_and_running(&self) -> (u32, u32) {
        self.rqs.iter().fold((0, 0), |(queued, running), rq| {
            let PerCpuLoadStats { queue_len, is_idle } = rq.lock().load_stats();
            (queued + queue_len, running + u32::from(!is_idle))
        })
    }
}

impl Default for ClassScheduler {
    fn default() -> Self {
        Self::new()
    }
}
