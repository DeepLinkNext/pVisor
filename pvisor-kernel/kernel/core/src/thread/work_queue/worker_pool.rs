// SPDX-License-Identifier: MPL-2.0

#![expect(dead_code)]

use core::{
    sync::atomic::{AtomicBool, AtomicU8, Ordering},
    time::Duration,
};

use ostd::{
    cpu::{CpuId, CpuSet},
    sync::WaitQueue,
    task::Task,
};

use super::{WorkItem, WorkPriority, WorkQueue, simple_scheduler::SimpleScheduler, worker::Worker};
use crate::{
    prelude::*,
    sched::{Nice, SchedPolicy},
    thread::{AsThread, kernel_thread::ThreadOptions},
    time::clocks::MonotonicClock,
};

/// A pool of workers.
///
/// The `WorkerPool` maintains workers created from different CPUs, while clustering workers
/// from the same CPU into a `LocalWorkerPool` for better management.
pub(crate) struct WorkerPool {
    local_pools: Vec<Arc<LocalWorkerPool>>,
    /// Monitor invokes `schedule()` in WorkerScheduler to determine whether there is a need for
    /// adding or removing workers.
    monitor: Arc<Monitor>,
    priority: WorkPriority,
    cpu_set: CpuSet,
    scheduler: Arc<dyn WorkerScheduler>,
    work_queues: SpinLock<Vec<Arc<WorkQueue>>>,
}

/// A set of workers for a specific CPU.
pub(crate) struct LocalWorkerPool {
    cpu_id: CpuId,
    idle_wait_queue: WaitQueue,
    parent: Weak<WorkerPool>,
    /// A liveness check for LocalWorkerPool. The monitor periodically clears heartbeat,
    /// and when a worker completes an item, it will be set to indicate that there is still
    /// an active worker. If there is no heartbeats and there are still pending work items,
    /// it suggests that more workers are needed.
    heartbeat: AtomicBool,
    workers: SpinLock<VecDeque<Arc<Worker>>>,
}

/// Schedule `Workers` for a `WorkerPool`.
///
/// Having an excessive number of Workers in WorkerPool may result in wastage of system
/// resources, while a shortage of workers may lead to longer response time for workitems.
/// A well-designed WorkerScheduler must strike a balance between resource utilization and response time.
pub(crate) trait WorkerScheduler: Sync + Send {
    /// Schedule workers in a worker pool. This needs to solve two problems: when to increase or decrease
    /// workers, and how to add or remove workers to keep the number of workers in a reasonable range.
    fn schedule(&self);
}

/// The `Monitor` is responsible for monitoring the `WorkerPool` for scheduling needs.
///
/// A missed wake requests immediate capacity. Stalled workers are checked separately.
pub(crate) struct Monitor {
    worker_pool: Weak<WorkerPool>,
    bound_task: Arc<Task>,
    work_available: WaitQueue,
    requests: AtomicU8,
}

const WATCH: u8 = 1;
const GROW: u8 = 2;

impl LocalWorkerPool {
    fn new(worker_pool: Weak<WorkerPool>, cpu_id: CpuId) -> Self {
        LocalWorkerPool {
            cpu_id,
            idle_wait_queue: WaitQueue::new(),
            parent: worker_pool,
            heartbeat: AtomicBool::new(false),
            workers: SpinLock::new(VecDeque::new()),
        }
    }

    fn add_worker(&self) {
        let worker = Worker::new(self.parent.clone(), self.cpu_id);
        self.workers.disable_irq().lock().push_back(worker.clone());
        worker.bound_task().as_thread().unwrap().run();
    }

    fn wake_worker(&self) -> bool {
        self.idle_wait_queue.wake_one()
    }

    fn has_workers(&self) -> bool {
        !self.workers.disable_irq().lock().is_empty()
    }

    fn has_pending_work_items(&self) -> bool {
        self.parent
            .upgrade()
            .unwrap()
            .has_pending_work_items(self.cpu_id)
    }

    fn heartbeat(&self) -> bool {
        self.heartbeat.load(Ordering::Acquire)
    }

    fn set_heartbeat(&self, heartbeat: bool) {
        self.heartbeat.store(heartbeat, Ordering::Release);
    }

    fn idle_current_worker(&self, worker: &Arc<Worker>) -> bool {
        use crate::time::wait::WaitTimeout;

        let ready = || (worker.is_destroying() || self.has_pending_work_items()).then_some(());
        // One permanent worker per activated CPU sleeps without a periodic timer.
        let primary = self
            .workers
            .disable_irq()
            .lock()
            .front()
            .is_some_and(|first| Arc::ptr_eq(first, worker));
        if primary {
            self.idle_wait_queue.wait_until(ready);
        } else if self
            .idle_wait_queue
            .wait_until_or_timeout(ready, &Duration::from_secs(1))
            .is_err()
        {
            // Only the idle worker itself retires, after withdrawing its wait registration.
            let mut workers = self.workers.disable_irq().lock();
            if workers.len() > 1 && !self.has_pending_work_items() {
                workers.retain(|w| !Arc::ptr_eq(w, worker));
                return false;
            }
        }
        !worker.is_destroying()
    }

    fn destroy_all_workers(&self) {
        for worker in self.workers.disable_irq().lock().iter() {
            worker.destroy();
        }
        self.idle_wait_queue.wake_all();
    }
}

impl WorkerPool {
    pub(crate) fn new(priority: WorkPriority, cpu_set: CpuSet) -> Arc<Self> {
        Arc::new_cyclic(|pool_ref| {
            let mut local_pools = Vec::new();
            for cpu_id in cpu_set.iter() {
                local_pools.push(Arc::new(LocalWorkerPool::new(pool_ref.clone(), cpu_id)));
            }
            WorkerPool {
                local_pools,
                monitor: Monitor::new(pool_ref.clone(), &priority),
                priority,
                cpu_set,
                scheduler: Arc::new(SimpleScheduler::new(pool_ref.clone())),
                work_queues: SpinLock::new(Vec::new()),
            }
        })
    }

    pub(crate) fn run(&self) {
        self.monitor.run();
    }

    /// Makes a newly pending `item` reach a worker.
    ///
    /// Prefer a local wake, then an eligible idle peer, before requesting growth.
    pub(super) fn notify_work(&self, item: &WorkItem) {
        let current = CpuId::current_racy();
        if item.is_valid_cpu(current)
            && let Some(local) = self.local_pools.iter().find(|l| l.cpu_id == current)
            && local.wake_worker()
        {
            return;
        }
        for local in &self.local_pools {
            if local.cpu_id != current && item.is_valid_cpu(local.cpu_id) && local.wake_worker() {
                return;
            }
        }
        self.request_growth();
    }

    pub(super) fn request_growth(&self) {
        self.notify_monitor(GROW);
    }

    // A successful wake does not guarantee progress if that worker blocks.
    pub(super) fn watch_backlog(&self) {
        self.notify_monitor(WATCH);
    }

    fn notify_monitor(&self, request: u8) {
        if self.monitor.requests.fetch_or(request, Ordering::AcqRel) & request == 0 {
            self.monitor.work_available.wake_one();
        }
    }

    fn has_backlog(&self) -> bool {
        self.local_pools
            .iter()
            .any(|local| self.has_pending_work_items(local.cpu_id))
    }

    pub(super) fn pending_count(&self) -> usize {
        self.work_queues
            .disable_irq()
            .lock()
            .iter()
            .map(|q| q.pending_count())
            .sum()
    }

    fn add_missing_workers(&self) {
        let mut budget = self.pending_count();
        for local in &self.local_pools {
            if budget == 0 {
                break;
            }
            if !local.has_workers() && self.has_pending_work_items(local.cpu_id) {
                local.add_worker();
                budget -= 1;
            }
        }
    }

    pub(crate) fn assign_work_queue(&self, work_queue: Arc<WorkQueue>) {
        self.work_queues.disable_irq().lock().push(work_queue);
    }

    pub(crate) fn has_pending_work_items(&self, request_cpu: CpuId) -> bool {
        self.work_queues
            .disable_irq()
            .lock()
            .iter()
            .any(|work_queue| work_queue.has_pending_work_items(request_cpu))
    }

    pub(crate) fn schedule(&self) {
        self.scheduler.schedule();
    }

    pub(crate) fn num_workers(&self, cpu_id: CpuId) -> u16 {
        self.local_pool(cpu_id).workers.disable_irq().lock().len() as u16
    }

    pub(crate) fn cpu_set(&self) -> &CpuSet {
        &self.cpu_set
    }

    pub(super) fn fetch_pending_work_item(&self, request_cpu: CpuId) -> Option<Arc<WorkItem>> {
        for work_queue in self.work_queues.disable_irq().lock().iter() {
            let item = work_queue.dequeue(request_cpu);
            if item.is_some() {
                return item;
            }
        }
        None
    }

    fn local_pool(&self, cpu_id: CpuId) -> &Arc<LocalWorkerPool> {
        self.local_pools
            .iter()
            .find(|local_pool: &&Arc<LocalWorkerPool>| local_pool.cpu_id == cpu_id)
            .unwrap()
    }

    pub(super) fn wake_worker(&self, cpu_id: CpuId) -> bool {
        self.local_pool(cpu_id).wake_worker()
    }

    pub(super) fn add_worker(&self, cpu_id: CpuId) {
        self.local_pool(cpu_id).add_worker();
    }

    pub(super) fn is_high_priority(&self) -> bool {
        self.priority == WorkPriority::High
    }

    pub(super) fn heartbeat(&self, cpu_id: CpuId) -> bool {
        self.local_pool(cpu_id).heartbeat()
    }

    pub(super) fn set_heartbeat(&self, cpu_id: CpuId, heartbeat: bool) {
        self.local_pool(cpu_id).set_heartbeat(heartbeat)
    }

    pub(super) fn idle_current_worker(&self, cpu_id: CpuId, worker: &Arc<Worker>) -> bool {
        self.local_pool(cpu_id).idle_current_worker(worker)
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        for local_pool in self.local_pools.iter() {
            local_pool.destroy_all_workers();
        }
        self.monitor.work_available.wake_one();
    }
}

impl Monitor {
    pub(crate) fn new(worker_pool: Weak<WorkerPool>, priority: &WorkPriority) -> Arc<Self> {
        Arc::new_cyclic(|monitor_ref| {
            let weal_monitor = monitor_ref.clone();
            let task_fn = Box::new(move || {
                let current_monitor: Arc<Monitor> = weal_monitor.upgrade().unwrap();
                current_monitor.run_monitor_loop();
            });
            let cpu_affinity = CpuSet::new_full();
            let sched_policy = SchedPolicy::Fair(match priority {
                WorkPriority::High => Nice::MIN,
                WorkPriority::Normal => Nice::default(),
            });
            let bound_task = ThreadOptions::new(task_fn)
                .cpu_affinity(cpu_affinity)
                .sched_policy(sched_policy)
                .build();
            Self {
                worker_pool,
                bound_task,
                work_available: WaitQueue::new(),
                requests: AtomicU8::new(0),
            }
        })
    }

    pub(crate) fn run(&self) {
        self.bound_task.as_thread().unwrap().run()
    }

    fn run_monitor_loop(self: &Arc<Self>) {
        use crate::time::wait::WaitTimeout;

        let clock = MonotonicClock::get();
        let mut check_at = None;
        loop {
            // Keep WATCH latched until the deadline. Further bursts need
            // neither a monitor wake nor another timeout registration.
            let mask = if check_at.is_some() {
                GROW
            } else {
                GROW | WATCH
            };
            let requested = || {
                (self.requests.load(Ordering::Acquire) & mask != 0
                    || self.worker_pool.strong_count() == 0)
                    .then_some(())
            };
            if let Some(deadline) = check_at {
                let delay = Duration::saturating_sub(deadline, clock.read_time());
                let _ = self.work_available.wait_until_or_timeout(requested, &delay);
            } else {
                self.work_available.wait_until(requested);
            }
            let Some(pool) = self.worker_pool.upgrade() else {
                return;
            };
            let now = clock.read_time();
            let expired = check_at.is_some_and(|deadline| now >= deadline);
            let keep = if expired { 0 } else { WATCH };
            let requests = self.requests.fetch_and(keep, Ordering::AcqRel);
            if (expired || requests & WATCH == 0) && !pool.has_backlog() {
                check_at = None;
                continue;
            }
            // New submissions must not keep postponing the stall check.
            if expired {
                pool.schedule();
                check_at = None;
            } else if requests & GROW != 0 {
                pool.add_missing_workers();
            }
            if check_at.is_none() {
                for local in &pool.local_pools {
                    local.set_heartbeat(false);
                }
                check_at = Some(now + Duration::from_millis(100));
            }
        }
    }
}
