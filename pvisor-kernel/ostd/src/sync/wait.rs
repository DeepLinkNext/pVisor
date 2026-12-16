// SPDX-License-Identifier: MPL-2.0

use alloc::{sync::Arc, vec::Vec};
use core::{
    ops::Deref,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
};

use super::{LocalIrqDisabled, SpinLock};
use crate::task::{Task, scheduler};
use smallvec::SmallVec;

// # Explanation on the memory orders
//
// ```
// [CPU 1 (the waker)]     [CPU 2 (the waiter)]
// cond = true;
// wake_up();
//                         wait();
//                         if cond { /* .. */ }
// ```
//
// As soon as the waiter is woken up by the waker, it must see the true condition. This is
// trivially satisfied if `wake_up()` and `wait()` synchronize with a lock. But if they synchronize
// with an atomic variable, `wake_up()` must access the variable with `Ordering::Release` and
// `wait()` must access the variable with `Ordering::Acquire`.
//
// Examples of `wake_up()`:
//  - `WaitQueue::wake_one()`
//  - `WaitQueue::wake_all()`
//  - `Waker::wake_up()`
//
// Examples of `wait()`:
//  - `WaitQueue::wait_until()`
//  - `Waiter::wait()`
//  - `Waiter::drop()`
//
// Note that dropping a waiter must be treated as a `wait()` with zero timeout, because we need to
// make sure that the wake event isn't lost in this case.

const NONE: u32 = u32::MAX;

struct Slot {
    waker: Option<Arc<Waker>>,
    prev: u32,
    next: u32,
    ticket: u64,
}

// Stable indices give registrations direct removal without raw pointers.
// Vacant slots reuse `next` for the free list.
struct Wakers {
    slots: Vec<Slot>,
    first: u32,
    last: u32,
    free: u32,
    next_ticket: u64,
}

impl Wakers {
    const fn new() -> Self {
        Self {
            slots: Vec::new(),
            first: NONE,
            last: NONE,
            free: NONE,
            next_ticket: 0,
        }
    }

    fn push(&mut self, waker: Arc<Waker>) -> u32 {
        let slot = Slot {
            waker: Some(waker),
            prev: self.last,
            next: NONE,
            ticket: self.next_ticket,
        };
        self.next_ticket = self.next_ticket.wrapping_add(1);
        let index = if self.free == NONE {
            assert!(self.slots.len() < NONE as usize);
            self.slots.push(slot);
            (self.slots.len() - 1) as u32
        } else {
            let index = self.free;
            self.free = self.slots[index as usize].next;
            self.slots[index as usize] = slot;
            index
        };
        if self.last == NONE {
            self.first = index;
        } else {
            self.slots[self.last as usize].next = index;
        }
        self.last = index;
        index
    }

    fn remove(&mut self, index: u32) -> Arc<Waker> {
        let slot = &mut self.slots[index as usize];
        let (prev, next) = (slot.prev, slot.next);
        let waker = slot.waker.take().unwrap();
        slot.next = self.free;
        self.free = index;
        if prev == NONE {
            self.first = next;
        } else {
            self.slots[prev as usize].next = next;
        }
        if next == NONE {
            self.last = prev;
        } else {
            self.slots[next as usize].prev = prev;
        }
        waker.queued.store(false, Ordering::Release);
        waker
    }
}

/// A wait queue.
///
/// One may wait on a wait queue to put its executing thread to sleep.
/// Multiple threads may be the waiters of a wait queue.
/// Other threads may invoke the `wake`-family methods of a wait queue to
/// wake up one or many waiting threads.
pub struct WaitQueue {
    // Active registrations, excluding vacant slots.
    num_wakers: AtomicU32,
    wakers: SpinLock<Wakers, LocalIrqDisabled>,
}

impl WaitQueue {
    /// Creates a new, empty wait queue.
    pub const fn new() -> Self {
        WaitQueue {
            num_wakers: AtomicU32::new(0),
            wakers: SpinLock::new(Wakers::new()),
        }
    }

    /// Waits until some condition is met.
    ///
    /// This method takes a closure that tests a user-given condition.
    /// The method only returns if the condition returns `Some(_)`.
    /// A waker thread should first make the condition `Some(_)`, then invoke the
    /// `wake`-family method. This ordering is important to ensure that waiter
    /// threads do not lose any wakeup notifications.
    ///
    /// By taking a condition closure, this wait-wakeup mechanism becomes
    /// more efficient and robust.
    #[track_caller]
    pub fn wait_until<F, R>(&self, mut cond: F) -> R
    where
        F: FnMut() -> Option<R>,
    {
        if let Some(res) = cond() {
            return res;
        }

        let (waiter, mut registration) = Waiter::new_registered();
        let cond = || {
            registration.enqueue(self);
            cond()
        };
        waiter
            .wait_until_or_cancelled(cond, || Ok::<(), ()>(()))
            .unwrap()
    }

    /// Wakes up one waiting thread, if there is one at the point of time when this method is
    /// called, returning whether such a thread was woken up.
    pub fn wake_one(&self) -> bool {
        // Fast path
        if self.is_empty() {
            return false;
        }

        while let Some(waker) = self.pop() {
            if waker.wake_up() {
                return true;
            }
        }
        false
    }

    /// Wakes up all waiting threads, returning the number of threads that were woken up.
    pub fn wake_all(&self) -> usize {
        // Fast path
        if self.is_empty() {
            return 0;
        }

        let mut num_woken = 0;
        let mut wakers = self.wakers.lock();
        let end = wakers.next_ticket;
        loop {
            let mut batch = SmallVec::<[Arc<Waker>; 16]>::new();
            while batch.len() < batch.capacity() && wakers.first != NONE {
                let first = wakers.first;
                // Exclude re-registrations even if original waiters cancelled.
                if wakers.slots[first as usize]
                    .ticket
                    .wrapping_sub(end)
                    .cast_signed()
                    >= 0
                {
                    break;
                }
                batch.push(wakers.remove(first));
            }
            self.num_wakers
                .fetch_sub(batch.len() as u32, Ordering::Release);
            let more = batch.len() == batch.capacity() && wakers.first != NONE;
            drop(wakers);
            num_woken += batch.into_iter().filter(|w| w.wake_up()).count();
            if !more {
                return num_woken;
            }
            wakers = self.wakers.lock();
        }
    }

    fn is_empty(&self) -> bool {
        // On x86-64, this generates `mfence; mov`, which is exactly the right way to implement
        // atomic loading with `Ordering::Release`. It performs much better than naively
        // translating `fetch_add(0)` to `lock; xadd`.
        self.num_wakers.fetch_add(0, Ordering::Release) == 0
    }

    fn pop(&self) -> Option<Arc<Waker>> {
        let mut wakers = self.wakers.lock();
        let first = wakers.first;
        if first == NONE {
            return None;
        }
        let waker = wakers.remove(first);
        self.num_wakers.fetch_sub(1, Ordering::Release);
        Some(waker)
    }
}

/// A waiter's sole queue membership. Dropping it withdraws an unconsumed entry.
#[must_use]
pub struct WaitRegistration<Q: Deref<Target = WaitQueue>> {
    queue: Option<(Q, u32)>,
    waker: Arc<Waker>,
}

impl<Q: Deref<Target = WaitQueue>> WaitRegistration<Q> {
    /// Registers before the condition check, replacing any previous registration.
    pub fn enqueue(&mut self, queue: Q) {
        self.withdraw();
        let index = {
            let mut wakers = queue.wakers.lock();
            let index = wakers.push(self.waker.clone());
            self.waker.queued.store(true, Ordering::Relaxed);
            queue.num_wakers.fetch_add(1, Ordering::Acquire);
            index
        };
        self.queue = Some((queue, index));
    }

    fn withdraw(&mut self) {
        let Some((queue, index)) = self.queue.take() else {
            return;
        };
        // A normal queue wake already removed the entry. Timer and signal wakes do not.
        if !self.waker.queued.load(Ordering::Acquire) {
            return;
        }
        let mut wakers = queue.wakers.lock();
        if self.waker.queued.load(Ordering::Relaxed) {
            assert!(Arc::ptr_eq(
                wakers.slots[index as usize].waker.as_ref().unwrap(),
                &self.waker
            ));
            wakers.remove(index);
            queue.num_wakers.fetch_sub(1, Ordering::Release);
        }
    }
}

impl<Q: Deref<Target = WaitQueue>> Drop for WaitRegistration<Q> {
    fn drop(&mut self) {
        self.withdraw();
    }
}

impl Default for WaitQueue {
    fn default() -> Self {
        Self::new()
    }
}

/// A waiter that can put the current thread to sleep until it is woken up by the associated
/// [`Waker`].
///
/// By definition, a waiter belongs to the current thread, so it cannot be sent to another thread
/// and its reference cannot be shared between threads.
pub struct Waiter {
    waker: Arc<Waker>,
}

impl !Send for Waiter {}
impl !Sync for Waiter {}

/// A waker that can wake up the associated [`Waiter`].
///
/// A waker can be created by calling [`Waiter::new_pair`]. This method creates an `Arc<Waker>` that can
/// be used across different threads.
pub struct Waker {
    has_woken: AtomicBool,
    queued: AtomicBool,
    task: Arc<Task>,
}

impl Waiter {
    /// Creates a waiter and its associated [`Waker`].
    pub fn new_pair() -> (Self, Arc<Waker>) {
        let waker = Arc::new(Waker {
            has_woken: AtomicBool::new(false),
            queued: AtomicBool::new(false),
            task: Task::current().unwrap().cloned(),
        });
        let waiter = Self {
            waker: waker.clone(),
        };
        (waiter, waker)
    }

    /// Creates a waiter and a reusable registration for borrowed or owned queues.
    pub fn new_registered<Q: Deref<Target = WaitQueue>>() -> (Self, WaitRegistration<Q>) {
        let (waiter, waker) = Self::new_pair();
        (waiter, WaitRegistration { queue: None, waker })
    }

    /// Waits until the waiter is woken up by calling [`Waker::wake_up`] on the associated
    /// [`Waker`].
    ///
    /// This method returns immediately if the waiter has been woken since the end of the last call
    /// to this method (or since the waiter was created, if this method has not been called
    /// before). Otherwise, it puts the current thread to sleep until the waiter is woken up.
    #[track_caller]
    pub fn wait(&self) {
        self.waker.do_wait();
    }

    /// Waits until some condition is met or the cancel condition becomes true.
    ///
    /// This method will return `Ok(_)` if the condition returns `Some(_)`, and will stop waiting
    /// if the cancel condition returns `Err(_)`. In this situation, this method will return the `Err(_)`
    /// generated by the cancel condition.
    #[track_caller]
    pub fn wait_until_or_cancelled<F, R, FCancel, E>(
        &self,
        mut cond: F,
        cancel_cond: FCancel,
    ) -> Result<R, E>
    where
        F: FnMut() -> Option<R>,
        FCancel: Fn() -> Result<(), E>,
    {
        loop {
            if let Some(res) = cond() {
                return Ok(res);
            };

            if let Err(e) = cancel_cond() {
                // Close the waker and check again to avoid missing a wake event.
                self.waker.close();
                return cond().ok_or(e);
            }

            self.wait();
        }
    }

    /// Gets the associated [`Waker`] of the current waiter.
    pub fn waker(&self) -> Arc<Waker> {
        self.waker.clone()
    }

    /// Returns the task that the associated waker will attempt to wake up.
    pub fn task(&self) -> &Arc<Task> {
        &self.waker.task
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        // When dropping the waiter, we need to close the waker to ensure that if someone wants to
        // wake up the waiter afterwards, they will perform a no-op.
        self.waker.close();
    }
}

impl Waker {
    /// Wakes up the associated [`Waiter`].
    ///
    /// This method returns `true` if the waiter is woken by this call. It returns `false` if the
    /// waiter has already been woken by a previous call to the method, or if the waiter has been
    /// dropped.
    ///
    /// Note that if this method returns `true`, it implies that the wake event will be properly
    /// delivered, _or_ that the waiter will be dropped after being woken. It's up to the caller to
    /// handle the latter case properly to avoid missing the wake event.
    pub fn wake_up(&self) -> bool {
        if self.has_woken.swap(true, Ordering::Release) {
            return false;
        }
        scheduler::unpark_target(self.task.clone());

        true
    }

    #[track_caller]
    fn do_wait(&self) {
        while !self.has_woken.swap(false, Ordering::Acquire) {
            scheduler::park_current(|| self.has_woken.load(Ordering::Acquire));
        }
    }

    fn close(&self) {
        // This must use `Ordering::Acquire`, although we do not care about the return value. See
        // the memory order explanation at the top of the file for details.
        let _ = self.has_woken.swap(true, Ordering::Acquire);
    }
}

#[cfg(ktest)]
mod test {
    use super::*;
    use crate::{prelude::*, task::TaskOptions};

    fn queue_wake<F>(wake: F)
    where
        F: Fn(&WaitQueue) + Sync + Send + 'static,
    {
        let queue = Arc::new(WaitQueue::new());
        let queue_cloned = queue.clone();

        let cond = Arc::new(AtomicBool::new(false));
        let cond_cloned = cond.clone();

        TaskOptions::new(move || {
            Task::yield_now();

            cond_cloned.store(true, Ordering::Relaxed);
            wake(&queue_cloned);
        })
        .data(())
        .spawn()
        .unwrap();

        queue.wait_until(|| cond.load(Ordering::Relaxed).then_some(()));

        assert!(cond.load(Ordering::Relaxed));
    }

    #[ktest]
    fn queue_condition_satisfied_after_registration() {
        let queue = WaitQueue::new();
        let mut checks = 0;
        queue.wait_until(|| {
            checks += 1;
            (checks == 2).then_some(())
        });
        assert!(queue.is_empty());
        assert_eq!(queue.wakers.lock().first, NONE);
    }

    #[ktest]
    fn cancelled_wait_with_final_recheck_releases_waker() {
        let queue = WaitQueue::new();
        let (waiter, mut registration) = Waiter::new_registered();
        let weak = Arc::downgrade(&waiter.waker);
        let result = waiter.wait_until_or_cancelled(
            || {
                registration.enqueue(&queue);
                None::<()>
            },
            || Err(()),
        );
        assert!(result.is_err());
        drop(registration);
        drop(waiter);
        assert!(queue.is_empty());
        assert!(weak.upgrade().is_none());
    }

    #[ktest]
    fn changing_conflict_moves_only_the_registered_waiter() {
        let first = Arc::new(WaitQueue::new());
        let second = Arc::new(WaitQueue::new());
        let (_waiter, mut moving) = Waiter::new_registered();
        let (_other, mut staying) = Waiter::new_registered();
        moving.enqueue(first.clone());
        staying.enqueue(first.clone());
        moving.enqueue(second.clone());
        assert_eq!(first.wake_all(), 1);
        drop(staying);
        assert!(first.is_empty());
        drop(moving);
        assert!(second.is_empty());
    }

    #[ktest]
    fn batch_wake_skips_cancelled_and_reused_slots() {
        let queue = WaitQueue::new();
        queue.wakers.lock().next_ticket = u64::MAX - 10;
        let mut entries = Vec::new();
        for _ in 0..40 {
            let (waiter, mut registration) = Waiter::new_registered();
            registration.enqueue(&queue);
            entries.push((waiter, registration));
        }
        entries.remove(17);
        entries[0].1.enqueue(&queue);
        assert!(Arc::ptr_eq(&queue.pop().unwrap(), &entries[1].0.waker));
        assert_eq!(queue.wake_all(), 38);
        drop(entries);
        assert!(queue.is_empty());
    }

    #[ktest]
    fn queue_wake_one() {
        queue_wake(|queue| {
            queue.wake_one();
        });
    }

    #[ktest]
    fn queue_wake_all() {
        queue_wake(|queue| {
            queue.wake_all();
        });
    }

    #[ktest]
    fn cancelled_entries_release_tasks_and_preserve_fifo() {
        let queue = WaitQueue::new();
        let (first, mut first_registration) = Waiter::new_registered();
        first_registration.enqueue(&queue);
        for _ in 0..2048 {
            let (waiter, mut registration) = Waiter::new_registered();
            let weak = Arc::downgrade(&waiter.waker);
            registration.enqueue(&queue);
            drop(registration);
            drop(waiter);
            assert!(weak.upgrade().is_none());
        }
        let (last, mut last_registration) = Waiter::new_registered();
        last_registration.enqueue(&queue);
        assert!(queue.wake_one());
        assert!(first.waker.has_woken.load(Ordering::Acquire));
        assert!(!last.waker.has_woken.load(Ordering::Acquire));
        first.wait();
        assert_eq!(queue.wake_all(), 1);
        last.wait();
        assert!(queue.is_empty());
        assert!(!queue.wake_one());
    }

    #[ktest]
    fn timeout_only_queue_prunes_expired_registrations() {
        let queue = WaitQueue::new();
        for _ in 0..2048 {
            let (waiter, mut registration) = Waiter::new_registered();
            registration.enqueue(&queue);
            drop(registration);
            drop(waiter);
            assert_eq!(queue.num_wakers.load(Ordering::Relaxed), 0);
        }
        assert_eq!(queue.wake_all(), 0);
        assert!(queue.is_empty());
    }

    #[ktest]
    fn waiter_wake_twice() {
        let (_waiter, waker) = Waiter::new_pair();

        assert!(waker.wake_up());
        assert!(!waker.wake_up());
    }

    #[ktest]
    fn waiter_wake_drop() {
        let (waiter, waker) = Waiter::new_pair();

        drop(waiter);
        assert!(!waker.wake_up());
    }

    #[ktest]
    fn waiter_wake_async() {
        let (waiter, waker) = Waiter::new_pair();

        let cond = Arc::new(AtomicBool::new(false));
        let cond_cloned = cond.clone();

        TaskOptions::new(move || {
            Task::yield_now();

            cond_cloned.store(true, Ordering::Relaxed);
            assert!(waker.wake_up());
        })
        .data(())
        .spawn()
        .unwrap();

        waiter.wait();

        assert!(cond.load(Ordering::Relaxed));
    }

    #[ktest]
    fn waiter_wake_reorder() {
        let (waiter, waker) = Waiter::new_pair();

        let cond = Arc::new(AtomicBool::new(false));
        let cond_cloned = cond.clone();

        let (waiter2, waker2) = Waiter::new_pair();

        let cond2 = Arc::new(AtomicBool::new(false));
        let cond2_cloned = cond2.clone();

        TaskOptions::new(move || {
            Task::yield_now();

            cond2_cloned.store(true, Ordering::Relaxed);
            assert!(waker2.wake_up());

            Task::yield_now();

            cond_cloned.store(true, Ordering::Relaxed);
            assert!(waker.wake_up());
        })
        .data(())
        .spawn()
        .unwrap();

        waiter.wait();
        assert!(cond.load(Ordering::Relaxed));

        waiter2.wait();
        assert!(cond2.load(Ordering::Relaxed));
    }
}
