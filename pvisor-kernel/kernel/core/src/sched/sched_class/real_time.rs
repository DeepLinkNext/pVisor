// SPDX-License-Identifier: MPL-2.0

use alloc::{collections::VecDeque, sync::Arc};
use core::{
    array,
    num::NonZero,
    sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed},
};

use aster_util::ranged_integer::RangedU8;
use bitvec::{BitArr, bitarr};
use ostd::{
    cpu::CpuId,
    task::{
        Task,
        scheduler::{EnqueueFlags, UpdateFlags},
    },
};

use super::{CurrentRuntime, SchedAttr, SchedClassRq, time::BASE_SLICE_NS};
use crate::thread::AsThread;

pub(crate) type RealTimePriority = RangedU8<1, 99>;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum RealTimePolicy {
    Fifo,
    RoundRobin {
        base_slice_factor: Option<NonZero<u32>>,
    },
}

impl Default for RealTimePolicy {
    fn default() -> Self {
        Self::RoundRobin {
            base_slice_factor: None,
        }
    }
}

impl RealTimePolicy {
    pub(crate) fn interval_ns(self) -> u64 {
        match self {
            RealTimePolicy::RoundRobin { base_slice_factor } => base_slice_factor
                .map_or(100_000_000, |factor| {
                    BASE_SLICE_NS * u64::from(factor.get())
                }),
            RealTimePolicy::Fifo => 0,
        }
    }

    fn to_time_slice(self) -> u64 {
        (self.interval_ns() as u128 * ostd::arch::tsc_freq() as u128 / 1_000_000_000) as u64
    }
}

/// Internal priority (lower wins) and RR quantum in scheduler clocks.
#[derive(Debug)]
pub(crate) struct RealTimeAttr {
    prio: AtomicU8,
    time_slice: AtomicU64, // 0 for SCHED_FIFO; other for SCHED_RR
}

impl RealTimeAttr {
    pub(crate) fn new(prio: u8, policy: RealTimePolicy) -> Self {
        RealTimeAttr {
            prio: prio.into(),
            time_slice: AtomicU64::new(policy.to_time_slice()),
        }
    }

    pub(crate) fn update(&self, prio: u8, policy: RealTimePolicy) {
        self.prio.store(prio, Relaxed);
        self.time_slice.store(policy.to_time_slice(), Relaxed);
    }
}

struct PrioArray {
    map: BitArr![for 100],
    queue: [VecDeque<Arc<Task>>; 100],
}

impl core::fmt::Debug for PrioArray {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PrioArray")
            .field_with("map", |f| {
                f.debug_list().entries(self.map.iter_ones()).finish()
            })
            .field_with("queue", |f| {
                f.debug_list()
                    .entries(
                        (self.queue.iter().flatten())
                            .map(|task| task.as_thread().unwrap().sched_attr()),
                    )
                    .finish()
            })
            .finish()
    }
}

impl PrioArray {
    fn enqueue(&mut self, thread: Arc<Task>, prio: u8, interrupted: bool) {
        let queue = &mut self.queue[usize::from(prio)];
        let is_empty = queue.is_empty();
        if interrupted {
            queue.push_front(thread);
        } else {
            queue.push_back(thread);
        }
        if is_empty {
            self.map.set(usize::from(prio), true);
        }
    }

    fn pop(&mut self) -> Option<Arc<Task>> {
        let mut iter = self.map.iter_ones();
        let prio = iter.next()? as u8;

        let queue = &mut self.queue[usize::from(prio)];
        let thread = queue.pop_front().unwrap();

        if queue.is_empty() {
            self.map.set(usize::from(prio), false);
        }
        Some(thread)
    }

    fn peek_prio(&self) -> Option<u8> {
        let prio = self.map.iter_ones().next()?;
        Some(prio as u8)
    }
}

/// FIFO and RR share one ordered set of runnable priorities per CPU.
#[derive(Debug)]
pub(super) struct RealTimeClassRq {
    #[expect(unused)]
    cpu: CpuId,
    ready: PrioArray,
    nr_running: usize,
}

impl RealTimeClassRq {
    pub(super) fn remove(&mut self, attr: &SchedAttr) -> Option<Arc<Task>> {
        let prio = usize::from(attr.real_time.prio.load(Relaxed));
        let queue = &mut self.ready.queue[prio];
        let index = queue
            .iter()
            .position(|task| core::ptr::eq(task.as_thread().unwrap().sched_attr(), attr))?;
        let task = queue.remove(index)?;
        if queue.is_empty() {
            self.ready.map.set(prio, false);
        }
        self.nr_running -= 1;
        Some(task)
    }

    pub(crate) fn new(cpu: CpuId) -> RealTimeClassRq {
        RealTimeClassRq {
            cpu,
            ready: PrioArray {
                map: bitarr![0; 100],
                queue: array::from_fn(|_| VecDeque::new()),
            },
            nr_running: 0,
        }
    }

    pub(super) fn enqueue_rt(&mut self, task: Arc<Task>, interrupted: bool) {
        let attr = task.as_thread().unwrap().sched_attr();
        let prio = attr.real_time.prio.load(Relaxed);
        self.ready.enqueue(task, prio, interrupted);
        self.nr_running += 1;
    }

    pub(super) fn can_yield(&self, attr: &SchedAttr) -> bool {
        self.ready
            .peek_prio()
            .is_some_and(|prio| prio <= attr.real_time.prio.load(Relaxed))
    }

    pub(super) fn preemption_delay(&self, rt: &CurrentRuntime, attr: &SchedAttr) -> Option<u64> {
        let attr = &attr.real_time;
        match self.ready.peek_prio()?.cmp(&attr.prio.load(Relaxed)) {
            core::cmp::Ordering::Less => Some(0),
            core::cmp::Ordering::Equal => NonZero::new(attr.time_slice.load(Relaxed))
                .map(|slice| slice.get().saturating_sub(rt.period_delta)),
            core::cmp::Ordering::Greater => None,
        }
    }
}

impl SchedClassRq for RealTimeClassRq {
    fn enqueue(&mut self, entity: Arc<Task>, _: Option<EnqueueFlags>) {
        self.enqueue_rt(entity, false);
    }

    fn len(&self) -> usize {
        self.nr_running
    }

    fn is_empty(&self) -> bool {
        self.nr_running == 0
    }

    fn pick_next(&mut self) -> Option<Arc<Task>> {
        if self.nr_running == 0 {
            return None;
        }

        self.ready.pop().inspect(|_| self.nr_running -= 1)
    }

    fn update_current(
        &mut self,
        rt: &CurrentRuntime,
        attr: &SchedAttr,
        flags: UpdateFlags,
    ) -> bool {
        match flags {
            UpdateFlags::Tick => self.preemption_delay(rt, attr) == Some(0),
            UpdateFlags::Yield => self.can_yield(attr),
            UpdateFlags::Wait | UpdateFlags::Exit => !self.is_empty(),
        }
    }
}
