// SPDX-License-Identifier: MPL-2.0

use alloc::sync::Weak;

use super::worker_pool::{WorkerPool, WorkerScheduler};

/// Add at most one replacement per stalled CPU, bounded by queued demand.
pub(crate) struct SimpleScheduler {
    worker_pool: Weak<WorkerPool>,
}

impl SimpleScheduler {
    pub(crate) fn new(worker_pool: Weak<WorkerPool>) -> Self {
        Self { worker_pool }
    }
}

const WORKER_LIMIT: u16 = 16;

impl WorkerScheduler for SimpleScheduler {
    fn schedule(&self) {
        let worker_pool = self.worker_pool.upgrade().unwrap();
        let mut budget = worker_pool.pending_count();
        for cpu_id in worker_pool.cpu_set().iter() {
            if budget == 0 {
                break;
            }
            if !worker_pool.has_pending_work_items(cpu_id) {
                continue;
            }
            if worker_pool.wake_worker(cpu_id) {
                budget -= 1;
            } else if !worker_pool.heartbeat(cpu_id)
                && worker_pool.num_workers(cpu_id) < WORKER_LIMIT
            {
                worker_pool.add_worker(cpu_id);
                budget -= 1;
            }
        }
    }
}
