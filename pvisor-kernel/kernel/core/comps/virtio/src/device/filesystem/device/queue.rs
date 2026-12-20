// SPDX-License-Identifier: MPL-2.0

//! Virtio-fs request queue management.
//!
//! This module defines [`FsRequestQueue`], which submits [`FuseRequest`] values
//! to a virtqueue, tracks in-flight requests, and completes replies outside the
//! IRQ-disabled queue lock.

use alloc::{collections::VecDeque, sync::Arc, vec::Vec};
use core::{
    mem,
    sync::atomic::{AtomicU64, Ordering},
};

use aster_fuse::{FuseError, FuseOpcode};
use aster_softirq::{BottomHalfDisabled, Taskless};
use aster_util::{mem_obj_slice::Slice, slot_vec::SlotVec};
use dma_pool::DmaBuffer;
use ostd::{
    mm::dma::{FromDevice, ToDevice},
    sync::{LocalIrqDisabled, SpinGuardian, SpinLock, WaitQueue},
};
use smallvec::SmallVec;
use spin::Once;

use super::request::FuseRequest;
use crate::queue::VirtQueue;

/// Maximum virtqueue descriptors used by one FUSE request.
///
/// A request may contain a request header, multiple read/write payload buffers,
/// a reply header, and a write reply payload. Operation-specific limits reserve
/// descriptors for these fixed parts and keep one request from exhausting a
/// queue.
pub(crate) const MAX_DMA_BUFS_PER_REQUEST: usize = 64;

#[derive(Clone, Copy)]
pub(super) enum Inline {
    Off,
    Getattr,
    Metadata,
}

#[derive(Clone, Copy)]
pub(super) enum SubmitMode {
    Interrupt(Inline),
    Handoff,
    Auto { inline: Inline, gap_ticks: u64 },
}

#[derive(Default)]
struct Burst {
    previous: Option<u64>,
    missed_once: bool,
    skip: u8,
}

impl Burst {
    fn should_poll(&mut self, now: u64, gap: u64) -> bool {
        let previous = self.previous.replace(now);
        if !previous.is_some_and(|t| now.wrapping_sub(t) <= gap) {
            self.missed_once = false;
            self.skip = 0;
            return false;
        }
        if self.skip != 0 {
            self.skip -= 1;
            return false;
        }
        true
    }

    fn record(&mut self, completed: bool) {
        if !completed && self.missed_once {
            self.skip = 8;
            self.missed_once = false;
        } else {
            self.missed_once = !completed;
        }
    }
}

/// A virtio-fs request queue and its in-flight request state.
pub(super) struct FsRequestQueue {
    last_parent: AtomicU64,
    inner: SpinLock<FsRequestQueueInner, LocalIrqDisabled>,
    taskless: Once<Arc<Taskless>>,
    mode: SubmitMode,
}

struct FsRequestQueueInner {
    queue: VirtQueue,
    admission: DescriptorWaiters,
    in_flight_requests: SlotVec<FuseRequest>,
    pending_completions: Vec<CompletedFuseRequest>,
    spare_completions: Vec<CompletedFuseRequest>,
    burst: Burst,
}

struct DescriptorWait {
    needed: usize,
    queue: WaitQueue,
}

#[derive(Default)]
struct DescriptorWaiters {
    pending: VecDeque<Arc<DescriptorWait>>,
}

impl DescriptorWaiters {
    fn enqueue(&mut self, waiter: &Arc<DescriptorWait>) {
        self.pending.push_back(waiter.clone());
    }

    // Keep the head in place until it submits. New arrivals cannot steal its
    // descriptors between dropping the IRQ lock and delivering the wake.
    fn next(&self, available: usize) -> Option<Arc<DescriptorWait>> {
        self.pending
            .front()
            .filter(|w| w.needed <= available)
            .cloned()
    }

    fn admit(
        &mut self,
        available: usize,
        needed: usize,
        waiter: Option<&Arc<DescriptorWait>>,
    ) -> bool {
        if needed > available {
            return false;
        }
        match (self.pending.front(), waiter) {
            (None, None) => true,
            (Some(head), Some(waiter)) if Arc::ptr_eq(head, waiter) => {
                self.pending.pop_front();
                true
            }
            _ => false,
        }
    }

    fn cancel(&mut self, waiter: &Arc<DescriptorWait>) {
        if let Some(index) = self.pending.iter().position(|w| Arc::ptr_eq(w, waiter)) {
            self.pending.remove(index);
        }
    }
}

struct CompletedFuseRequest {
    request: FuseRequest,
    reply_len: usize,
}

impl FsRequestQueue {
    /// Creates a request queue backed by a virtqueue.
    pub(super) fn new(queue: VirtQueue, mode: SubmitMode) -> Arc<Self> {
        Arc::new(Self {
            last_parent: AtomicU64::new(0),
            inner: SpinLock::new(FsRequestQueueInner {
                queue,
                admission: DescriptorWaiters::default(),
                in_flight_requests: SlotVec::new(),
                pending_completions: Vec::new(),
                spare_completions: Vec::new(),
                burst: Burst::default(),
            }),
            taskless: Once::new(),
            mode,
        })
    }

    /// Initializes the deferred completion handler for this queue.
    pub(super) fn init_completion_taskless(self: &Arc<Self>) {
        let queue_weak = Arc::downgrade(self);

        self.taskless.call_once(|| {
            Taskless::new(move || {
                let Some(queue) = queue_weak.upgrade() else {
                    return;
                };

                let mut completions = {
                    let mut inner = queue.inner.lock();
                    if inner.pending_completions.is_empty() {
                        return;
                    }
                    let spare = mem::take(&mut inner.spare_completions);
                    mem::replace(&mut inner.pending_completions, spare)
                };
                for completion in completions.drain(..) {
                    completion.request.finish_reply(completion.reply_len);
                }
                // A Taskless never runs concurrently with itself. IRQs may have
                // populated the new pending batch while callbacks were running.
                queue.inner.lock().spare_completions = completions;
            })
        });
    }

    /// Collisions between threads sharing a lane affect only the routing hint.
    pub(super) fn same_parent(&self, parent: u64) -> bool {
        if self.last_parent.load(Ordering::Relaxed) == parent {
            return true;
        }
        self.last_parent.store(parent, Ordering::Relaxed);
        false
    }

    /// A routing hint only; descriptor admission still runs under the queue lock.
    pub(super) fn idle(&self) -> bool {
        self.inner.try_lock().is_some_and(|inner| {
            inner.in_flight_requests.is_empty() && inner.admission.pending.is_empty()
        })
    }

    /// Submits a FUSE request to the virtqueue.
    pub(super) fn add_request(
        &self,
        request: FuseRequest,
        opcode: FuseOpcode,
        deferred: bool,
        wait: Option<&super::WalWait<'_>>,
    ) -> Result<(), FuseError> {
        let num_dma_bufs = request.num_dma_bufs();
        debug_assert!(num_dma_bufs <= MAX_DMA_BUFS_PER_REQUEST);

        let mut request = Some(request);

        let mut completed = None;
        let mut submit = |waiter: Option<&Arc<DescriptorWait>>| {
            let mut inner = self.inner.lock();
            let available = inner.queue.available_desc();
            if !inner.admission.admit(available, num_dma_bufs, waiter) {
                return false;
            }

            let alone = inner.in_flight_requests.is_empty();
            let metadata = matches!(
                opcode,
                FuseOpcode::Lookup | FuseOpcode::Getattr | FuseOpcode::CheckMountpoint
            );
            let eligible = alone && (metadata || opcode == FuseOpcode::Write);
            let (inline, poll) = match self.mode {
                SubmitMode::Interrupt(inline) => (inline, false),
                SubmitMode::Handoff => (Inline::Off, eligible),
                SubmitMode::Auto { inline, gap_ticks } => {
                    let poll = if eligible {
                        inner.burst.should_poll(ostd::arch::read_tsc(), gap_ticks)
                    } else {
                        inner.burst = Burst::default();
                        false
                    };
                    (inline, poll)
                }
            };
            let can_inline = alone
                && !deferred
                && match inline {
                    Inline::Off => false,
                    Inline::Getattr => opcode == FuseOpcode::Getattr,
                    Inline::Metadata => metadata,
                };
            if poll {
                inner.queue.disable_callback();
            }
            let request = request.take().unwrap();
            let token = {
                let request_bufs = request
                    .request_bufs()
                    .iter()
                    .map(|buf| buf.as_dma_slice())
                    .collect::<SmallVec<[&Slice<DmaBuffer<ToDevice>>; 2]>>();
                let reply_bufs = request
                    .waiter()
                    .reply_bufs()
                    .iter()
                    .map(|buf| buf.as_dma_slice())
                    .collect::<SmallVec<[&Slice<DmaBuffer<FromDevice>>; 2]>>();

                inner
                    .queue
                    .add_dma_bufs(request_bufs.as_slice(), reply_bufs.as_slice())
                    .unwrap()
            };
            inner.in_flight_requests.put_at(token as usize, request);

            if poll || !can_inline || !inner.queue.notify_inline_metadata() {
                if inner.queue.should_notify() {
                    inner.queue.notify();
                }
                if !poll {
                    return true;
                }
                // Metadata can fall back to inline dispatch after polling.
                let budget = if metadata && matches!(self.mode, SubmitMode::Auto { .. }) {
                    256
                } else {
                    512
                };
                for _ in 0..budget {
                    if inner.queue.used_progress_hint() {
                        break;
                    }
                    core::hint::spin_loop();
                }
                // Arm first; pop_used/can_pop fences before rereading used.idx.
                inner.queue.enable_callback();
            }
            let mut used = inner.queue.pop_used().ok();
            if poll && matches!(self.mode, SubmitMode::Auto { .. }) {
                inner.burst.record(used.is_some());
                // An unclaimed metadata request can complete on this vCPU even
                // if the worker was descheduled. A worker-owned request keeps
                // its normal completion path with interrupts already armed.
                if used.is_none() && can_inline && inner.queue.notify_inline_metadata() {
                    used = inner.queue.pop_used().ok();
                }
            }
            completed = used.map(|(used, len)| {
                debug_assert_eq!(used, token);
                CompletedFuseRequest {
                    request: inner.in_flight_requests.remove(used as usize).unwrap(),
                    reply_len: len as usize,
                }
            });
            true
        };
        if !submit(None) {
            let waiter = Arc::new(DescriptorWait {
                needed: num_dma_bufs,
                queue: WaitQueue::new(),
            });
            self.inner.lock().admission.enqueue(&waiter);
            // Recheck after registration: descriptors can arrive before sleep.
            let mut ready = || submit(Some(&waiter));
            let submitted = if let Some(wait) = wait {
                wait(&waiter.queue, &mut ready)
            } else {
                super::wait_for_request(&waiter.queue, &mut ready)
            };
            let mut inner = self.inner.lock();
            if !submitted {
                inner.admission.cancel(&waiter);
            }
            let next = inner.admission.next(inner.queue.available_desc());
            drop(inner);
            if let Some(next) = next {
                next.queue.wake_one();
            }
            if !submitted {
                return Err(FuseError::TimedOut);
            }
        }

        if let Some(completed) = completed {
            if deferred {
                // In task context, releasing the BH guard dispatches pending softirqs.
                // The Taskless callback must not depend on a future hardware IRQ.
                let _bh = BottomHalfDisabled::guard();
                self.inner.lock().pending_completions.push(completed);
                self.schedule_completion_taskless();
            } else {
                completed.request.finish_reply(completed.reply_len);
            }
        }
        Ok(())
    }

    /// Moves completed virtqueue descriptors into the pending-completion list.
    pub(super) fn drain_completed_requests(&self) {
        let mut inner = self.inner.lock();
        let mut has_freed_descs = false;
        while let Ok((token, len)) = inner.queue.pop_used() {
            has_freed_descs = true;
            let reply_len = len as usize;
            let request = inner.in_flight_requests.remove(token as usize).unwrap();
            request.waiter().trace(super::RequestEvent::Interrupt);
            inner
                .pending_completions
                .push(CompletedFuseRequest { request, reply_len });
        }
        let next = if has_freed_descs {
            inner.admission.next(inner.queue.available_desc())
        } else {
            None
        };
        drop(inner);
        if let Some(next) = next {
            next.queue.wake_one();
        }
    }

    /// Schedules deferred completion processing for this queue.
    pub(super) fn schedule_completion_taskless(&self) {
        self.taskless.get().unwrap().schedule();
    }
}

#[cfg(ktest)]
mod tests {
    use super::{Arc, Burst, DescriptorWait, DescriptorWaiters, WaitQueue};
    use ostd::prelude::ktest;

    #[ktest]
    fn descriptor_handoff_respects_size_order_and_cancellation() {
        let mut waiting = DescriptorWaiters::default();
        let request = |needed| {
            Arc::new(DescriptorWait {
                needed,
                queue: WaitQueue::new(),
            })
        };
        let large = request(64);
        let small = request(2);
        assert!(!waiting.admit(63, 64, None));
        waiting.enqueue(&large);
        waiting.enqueue(&small);
        assert!(waiting.next(63).is_none());
        assert!(!waiting.admit(64, 2, None));
        assert!(!waiting.admit(64, 2, Some(&small)));
        assert!(Arc::ptr_eq(&waiting.next(64).unwrap(), &large));
        waiting.cancel(&large);
        assert!(Arc::ptr_eq(&waiting.next(2).unwrap(), &small));
        assert!(waiting.admit(2, 2, Some(&small)));
        assert!(waiting.next(64).is_none());
        assert!(waiting.admit(2, 2, None));
    }

    #[ktest]
    fn auto_starts_cold_and_backs_off_after_two_misses() {
        let mut b = Burst::default();
        assert!(!b.should_poll(0, 100));
        assert!(b.should_poll(100, 100));
        b.record(false);
        assert!(b.should_poll(101, 100));
        b.record(true);
        assert!(b.should_poll(102, 100));
        b.record(false);
        assert!(b.should_poll(103, 100));
        b.record(false);
        for t in 104..112 {
            assert!(!b.should_poll(t, 100));
        }
        assert!(b.should_poll(112, 100));
        b.record(true);
        assert!(!b.should_poll(213, 100));
        assert!(!b.should_poll(314, 100));
        assert!(b.should_poll(315, 100));
    }
}
