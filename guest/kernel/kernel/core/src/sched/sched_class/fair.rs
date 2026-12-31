// SPDX-License-Identifier: MPL-2.0

use alloc::{collections::BTreeMap, sync::Arc};
use core::sync::atomic::{AtomicU64, Ordering};

use ostd::{
    cpu::{CpuId, num_cpus},
    task::{
        Task,
        scheduler::{EnqueueFlags, UpdateFlags},
    },
};

use super::{
    CurrentRuntime, SchedAttr, SchedClassRq, SchedPolicy,
    time::{base_slice_clocks, min_period_clocks},
};
use crate::{
    sched::nice::{Nice, NiceValue},
    thread::AsThread,
};

const WEIGHT_0: u64 = 1024;
const IDLE_WEIGHT: u64 = 3;

pub(crate) const fn nice_to_weight(nice: Nice) -> u64 {
    // Calculated by the formula below:
    //
    //     weight = 1024 * 1.25^(-nice)
    //
    // We propose that every increment of the nice value results
    // in 12.5% change of the CPU load weight.
    const FACTOR_NUMERATOR: u64 = 5;
    const FACTOR_DENOMINATOR: u64 = 4;

    const NICE_TO_WEIGHT: [u64; 40] = const {
        let mut ret = [0; 40];

        let mut index = 0;
        let mut nice = NiceValue::MIN.get();
        while nice <= NiceValue::MAX.get() {
            ret[index] = match nice {
                0 => WEIGHT_0,
                nice @ 1.. => {
                    let numerator = FACTOR_DENOMINATOR.pow(nice as u32);
                    let denominator = FACTOR_NUMERATOR.pow(nice as u32);
                    WEIGHT_0 * numerator / denominator
                }
                nice => {
                    let numerator = FACTOR_NUMERATOR.pow((-nice) as u32);
                    let denominator = FACTOR_DENOMINATOR.pow((-nice) as u32);
                    WEIGHT_0 * numerator / denominator
                }
            };

            // Wake preemption compares weights instead of locking both policies.
            assert!(ret[index] > IDLE_WEIGHT);
            assert!(index == 0 || ret[index - 1] > ret[index]);
            index += 1;
            nice += 1;
        }
        ret
    };

    NICE_TO_WEIGHT[(nice.value().get() + 20) as usize]
}

/// The scheduling entity for the FAIR scheduling class.
///
/// The structure contains a significant indicator: `vruntime`.
///
/// # `vruntime`
///
/// The vruntime (virtual runtime) is calculated by the formula:
///
///     vruntime += runtime_delta * WEIGHT_0 / weight
///
/// and a thread with a lower vruntime gains a greater privilege to be
/// scheduled, making the whole run queue balanced on vruntime (thus FAIR).
///
/// # Scheduling periods
///
/// Scheduling periods are designed to calculate the time slice for each threads.
///
/// The time slice for each threads is calculated by the formula:
///
///     time_slice = period * weight / total_weight
///
/// where `total_weight` is the sum of all weights in the run queue including
/// the current thread and [`period`](FairClassRq::period) is calculated
/// regarding the number of running threads.
///
/// When a thread meets the condition below, it will be preempted to the
/// run queue. See [`FairClassRq::update_current`] for more details.
///
///     period_delta > time_slice
///         || vruntime > rq_min_vruntime + normalized_time_slice
///
/// Policy changes remove a queued task before changing its weight.
#[derive(Debug)]
pub(crate) struct FairAttr {
    weight: AtomicU64,
    vruntime: AtomicU64,
    // Stable while queued. The owning run queue serializes key changes.
    ticket: AtomicU64,
}

impl FairAttr {
    fn policy_weight(policy: SchedPolicy) -> u64 {
        match policy {
            // Linux WEIGHT_IDLEPRIO: changing nice must not boost SCHED_IDLE.
            SchedPolicy::UserIdle(_) => IDLE_WEIGHT,
            _ => nice_to_weight(policy.nice()),
        }
    }

    pub(crate) fn new(policy: SchedPolicy) -> Self {
        let weight = Self::policy_weight(policy);
        FairAttr {
            weight: weight.into(),
            vruntime: Default::default(),
            ticket: Default::default(),
        }
    }

    pub(crate) fn update(&self, policy: SchedPolicy) {
        self.weight
            .store(Self::policy_weight(policy), Ordering::Relaxed);
    }

    fn update_vruntime(&self, delta: u64, weight: u64) -> u64 {
        let delta = delta * WEIGHT_0 / weight;
        self.vruntime.fetch_add(delta, Ordering::Relaxed) + delta
    }

    fn weight(&self) -> u64 {
        self.weight.load(Ordering::Relaxed)
    }

    pub(super) fn preempts(&self, current: &Self) -> bool {
        self.weight() > current.weight()
    }

    pub(super) fn wakeup_preempts(&self, current: &Self, current_elapsed: u64) -> bool {
        let weight = self.weight();
        let current_weight = current.weight();
        if weight != current_weight {
            return weight > current_weight;
        }
        if weight == IDLE_WEIGHT {
            return false;
        }
        let incoming = self.vruntime.load(Ordering::Relaxed);
        let inflight = current_elapsed.saturating_mul(WEIGHT_0) / current_weight.max(1);
        let running = current
            .vruntime
            .load(Ordering::Relaxed)
            .saturating_add(inflight);
        incoming < running
    }

    pub(super) fn eligible_for_handoff(&self, current: &Self) -> bool {
        let weight = self.weight();
        weight != IDLE_WEIGHT
            && weight == current.weight()
            && self.vruntime.load(Ordering::Relaxed) <= current.vruntime.load(Ordering::Relaxed)
    }
}

/// The per-cpu run queue for the FAIR scheduling class.
///
/// See [`FairAttr`] for the explanation of vruntimes and scheduling periods.
///
/// Tickets preserve FIFO order among equal virtual runtimes.
#[derive(Debug)]
pub(super) struct FairClassRq {
    #[expect(unused)]
    cpu: CpuId,
    /// The ready-to-run threads.
    entities: BTreeMap<(u64, u64), Arc<Task>>,
    next_ticket: u64,
    /// The minimum of vruntime in the run queue. Serves as the initial
    /// value of newly-enqueued threads.
    min_vruntime: u64,
    total_weight: u64,
}

impl FairClassRq {
    pub(super) fn remove(&mut self, attr: &SchedAttr) -> Option<Arc<Task>> {
        let key = (
            attr.fair.vruntime.load(Ordering::Relaxed),
            attr.fair.ticket.load(Ordering::Relaxed),
        );
        // A sleeping task can still have a ticket from an earlier placement.
        let alloc::collections::btree_map::Entry::Occupied(entry) = self.entities.entry(key) else {
            return None;
        };
        if !core::ptr::eq(entry.get().as_thread().unwrap().sched_attr(), attr) {
            return None;
        }
        self.total_weight -= attr.fair.weight();
        Some(entry.remove())
    }

    pub(super) fn candidate(&self, cpu: CpuId) -> Option<Arc<Task>> {
        self.entities.values().find_map(|task| {
            let thread = task.as_thread().unwrap();
            super::can_pull(thread, cpu).then(|| task.clone())
        })
    }

    pub(super) fn lag(&self, attr: &SchedAttr) -> u64 {
        attr.fair
            .vruntime
            .load(Ordering::Relaxed)
            .saturating_sub(self.min_vruntime)
    }

    pub(super) fn restore_lag(&self, attr: &SchedAttr, lag: u64) {
        attr.fair
            .vruntime
            .store(self.min_vruntime.saturating_add(lag), Ordering::Relaxed);
    }

    pub(crate) fn new(cpu: CpuId) -> Self {
        Self {
            cpu,
            entities: BTreeMap::new(),
            next_ticket: 0,
            min_vruntime: 0,
            total_weight: 0,
        }
    }

    /// The scheduling period is calculated as the maximum of the following two values:
    ///
    /// 1. The minimum period value, defined by [`min_period_clocks`].
    /// 2. `period = min_granularity * n` where
    ///    `min_granularity = log2(1 + num_cpus) * base_slice_clocks`, and `n` is the number of
    ///    runnable threads (including the current running thread).
    ///
    /// The formula is chosen by 3 principles:
    ///
    /// 1. The scheduling period should reflect the running threads and CPUs;
    /// 2. The scheduling period should not be too low to limit the overhead of context switching;
    /// 3. The scheduling period should not be too high to ensure the scheduling latency
    ///    & responsiveness.
    fn period(&self) -> u64 {
        let base_slice_clks = base_slice_clocks();
        let min_period_clks = min_period_clocks();

        // `+ 1` means including the current running thread.
        let period_single_cpu =
            (base_slice_clks * (self.entities.len() + 1) as u64).max(min_period_clks);
        period_single_cpu * u64::from((1 + num_cpus()).ilog2())
    }

    /// The virtual time slice for each thread in the run queue, measured in vruntime clocks.
    fn vtime_slice(&self) -> u64 {
        self.period() / (self.entities.len() + 1) as u64
    }

    /// The time slice for each thread in the run queue, measured in sched clocks.
    fn time_slice(&self, period: u64, cur_weight: u64) -> u64 {
        if self.total_weight == cur_weight {
            period / 2
        } else {
            period * cur_weight / (self.total_weight + cur_weight)
        }
    }

    #[cfg(target_arch = "x86_64")]
    pub(super) fn preemption_delay(&self, rt: &CurrentRuntime, attr: &SchedAttr) -> Option<u64> {
        let (&(leftmost, _), _) = self.entities.first_key_value()?;
        let weight = attr.fair.weight();
        let vruntime = attr.fair.vruntime.load(Ordering::Relaxed);
        let period = self.period();
        let vtime_slice = period / (self.entities.len() + 1) as u64;
        let time_slice = self.time_slice(period, weight);
        let remaining_vruntime = (leftmost + vtime_slice + 1).saturating_sub(vruntime);
        let virtual_budget = (u128::from(remaining_vruntime) * u128::from(weight))
            .div_ceil(u128::from(WEIGHT_0))
            .min(u128::from(u64::MAX)) as u64;
        let slice_budget = (time_slice + 1).saturating_sub(rt.period_delta);
        Some(slice_budget.min(virtual_budget))
    }
}

impl SchedClassRq for FairClassRq {
    fn enqueue(&mut self, entity: Arc<Task>, flags: Option<EnqueueFlags>) {
        let fair_attr = &entity.as_thread().unwrap().sched_attr().fair;
        let vruntime = match flags {
            Some(EnqueueFlags::Spawn) => self.min_vruntime + self.vtime_slice(),
            _ => self.min_vruntime,
        };
        let weight = fair_attr.weight();

        let vruntime = fair_attr
            .vruntime
            .fetch_max(vruntime, Ordering::Relaxed)
            .max(vruntime);

        let ticket = self.next_ticket;
        self.next_ticket = ticket.wrapping_add(1);
        fair_attr.ticket.store(ticket, Ordering::Relaxed);
        assert!(self.entities.insert((vruntime, ticket), entity).is_none());
        self.total_weight += weight;
    }

    fn len(&self) -> usize {
        self.entities.len()
    }

    fn is_empty(&self) -> bool {
        self.entities.is_empty()
    }

    fn pick_next(&mut self) -> Option<Arc<Task>> {
        let (_, entity) = self.entities.pop_first()?;

        let sched_attr = entity.as_thread().unwrap().sched_attr();
        self.total_weight -= sched_attr.fair.weight();

        Some(entity)
    }

    fn update_current(
        &mut self,
        rt: &CurrentRuntime,
        attr: &SchedAttr,
        flags: UpdateFlags,
    ) -> bool {
        match flags {
            UpdateFlags::Tick | UpdateFlags::Yield | UpdateFlags::Wait => {
                let weight = attr.fair.weight();
                let vruntime = attr.fair.update_vruntime(rt.delta, weight);
                let Some((&(leftmost, _), _)) = self.entities.first_key_value() else {
                    self.min_vruntime = vruntime;
                    return false;
                };
                if flags == UpdateFlags::Yield {
                    // Requeue behind the first peer, not ahead of it: a newly
                    // spawned peer could otherwise be preempted before user return.
                    attr.fair.vruntime.fetch_max(leftmost, Ordering::Relaxed);
                    self.min_vruntime = leftmost;
                    return true;
                }
                self.min_vruntime = vruntime.min(leftmost);

                matches!(flags, UpdateFlags::Wait)
                    || rt.period_delta > self.time_slice(self.period(), weight)
                    || vruntime > self.min_vruntime + self.vtime_slice()
            }
            UpdateFlags::Exit => !self.is_empty(),
        }
    }
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;

    use super::*;
    use crate::thread::kernel_thread::ThreadOptions;

    #[ktest]
    fn fair_wakeup_matches_policy_order_including_user_idle() {
        let policies = || {
            (NiceValue::MIN.get()..=NiceValue::MAX.get()).flat_map(|value| {
                let nice = Nice::try_from(value).unwrap();
                [SchedPolicy::Fair(nice), SchedPolicy::UserIdle(nice)]
            })
        };
        for incoming in policies() {
            for running in policies() {
                assert_eq!(
                    FairAttr::new(incoming).preempts(&FairAttr::new(running)),
                    incoming.preempts(running)
                );
            }
        }
    }

    #[ktest]
    fn equal_weight_wakeup_preempts_a_sleeper_ahead_of_busy_runtime() {
        let incoming = FairAttr::new(SchedPolicy::default());
        let current = FairAttr::new(SchedPolicy::default());
        let granularity = base_slice_clocks();
        current.vruntime.store(1, Ordering::Relaxed);
        assert!(incoming.wakeup_preempts(&current, 0));
        current.vruntime.store(0, Ordering::Relaxed);
        assert!(!incoming.wakeup_preempts(&current, 0));
        assert!(incoming.wakeup_preempts(&current, granularity));
        incoming.vruntime.store(3, Ordering::Relaxed);
        current.vruntime.store(2, Ordering::Relaxed);
        assert!(!incoming.wakeup_preempts(&current, 0));
        assert!(!FairAttr::new(SchedPolicy::UserIdle(Nice::default())).wakeup_preempts(
            &FairAttr::new(SchedPolicy::UserIdle(Nice::default())),
            0
        ));
    }

    #[ktest]
    fn handoff_requires_equal_non_idle_weight_and_no_runtime_debt() {
        let peer = FairAttr::new(SchedPolicy::default());
        let running = FairAttr::new(SchedPolicy::default());
        assert!(peer.eligible_for_handoff(&running));
        peer.vruntime.store(1, Ordering::Relaxed);
        assert!(!peer.eligible_for_handoff(&running));
        running.vruntime.store(2, Ordering::Relaxed);
        assert!(peer.eligible_for_handoff(&running));
        peer.update(SchedPolicy::Fair(Nice::MAX));
        assert!(!peer.eligible_for_handoff(&running));
        peer.update(SchedPolicy::UserIdle(Nice::MIN));
        running.update(SchedPolicy::UserIdle(Nice::MAX));
        assert!(!peer.eligible_for_handoff(&running));
    }

    #[ktest]
    fn yield_does_not_leave_a_spawned_peer_behind() {
        let mut rq = FairClassRq::new(CpuId::bsp());
        let running = SchedAttr::new(SchedPolicy::default());
        let rt = CurrentRuntime::new();
        assert!(!rq.update_current(&rt, &running, UpdateFlags::Yield));
        rq.enqueue(ThreadOptions::new(|| {}).build(), Some(EnqueueFlags::Spawn));
        let (&(first, _), _) = rq.entities.first_key_value().unwrap();
        assert!(!rq.update_current(&rt, &running, UpdateFlags::Tick));
        assert!(rq.update_current(&rt, &running, UpdateFlags::Yield));
        assert_eq!(running.fair.vruntime.load(Ordering::Relaxed), first);
        assert_eq!(rq.min_vruntime, first);
    }

    #[ktest]
    fn remove_equal_vruntime_without_disturbing_peers() {
        let mut rq = FairClassRq::new(CpuId::bsp());
        let tasks: alloc::vec::Vec<_> =
            (0..32).map(|_| ThreadOptions::new(|| {}).build()).collect();
        for task in &tasks {
            rq.enqueue(task.clone(), None);
        }
        let attr = tasks[7].as_thread().unwrap().sched_attr();
        let removed = rq.remove(attr).unwrap();
        assert!(Arc::ptr_eq(&removed, &tasks[7]));
        assert!(rq.remove(attr).is_none());
        rq.enqueue(removed, None);
        for i in (0..32).filter(|&i| i != 7).chain([7]) {
            assert!(Arc::ptr_eq(&rq.pick_next().unwrap(), &tasks[i]));
        }
        assert_eq!(rq.total_weight, 0);
        assert!(rq.is_empty());
    }
}
