// SPDX-License-Identifier: MPL-2.0

//! Bounded ownership transfer of free buddy blocks to a page reporter.

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use ostd::{
    cpu::PinCurrentCpu,
    irq,
    mm::Paddr,
    sync::{LocalIrqDisabled, SpinLock},
};

use super::{TOTAL_FREE_SIZE, chunk::BuddyOrder, pools};

pub(super) const REPORT_ORDER: BuddyOrder = 9;
/// Size and alignment of an immediate report.
pub const REPORT_BYTES: usize = 2 << 20;

// No heap allocation or task wakeups while a pool lock is held. Count
// producers and the in-flight descriptor as well as queued blocks.
const CAPACITY: usize = 24;
type Notifier = fn(&irq::DisabledLocalIrqGuard);
struct Pending {
    notify: Option<Notifier>,
    limit: usize,
    reserved: usize,
    head: usize,
    len: usize,
    blocks: [Paddr; CAPACITY],
}
static PENDING: SpinLock<Pending, LocalIrqDisabled> = SpinLock::new(Pending {
    notify: None,
    limit: 0,
    reserved: 0,
    head: 0,
    len: 0,
    blocks: [0; CAPACITY],
});

/// Enables free-block collection. Call once, from the single reporting worker.
///
/// `notify` runs on the frame-free path with IRQs disabled and possibly with the
/// heap locked. It must only queue deferred work, not wake tasks or use the heap.
/// Use a bounded backlog for bursty frees in live-fork guests. The device
/// still receives only one descriptor at a time.
pub fn enable(notify: Notifier, backlog: bool) {
    let mut queue = PENDING.lock();
    assert!(queue.notify.is_none());
    queue.notify = Some(notify);
    queue.limit = if backlog { CAPACITY } else { 1 };
    IDLE_ENABLED.store(backlog, Ordering::Release);
}

pub(super) fn try_reserve() -> bool {
    let mut queue = PENDING.lock();
    if queue.reserved == queue.limit {
        return false;
    }
    let free = super::load_total_free_size();
    // Preserve the original single-slot threshold on small guests. Count
    // pending producers too, even before they debit the per-CPU counters.
    if free < 4 * REPORT_BYTES
        || (queue.reserved != 0 && (queue.reserved + 1) * REPORT_BYTES > free / 12)
    {
        return false;
    }
    queue.reserved += 1;
    true
}

pub(super) fn publish(guard: &irq::DisabledLocalIrqGuard, address: Paddr) {
    TOTAL_FREE_SIZE.sub(guard.current_cpu(), REPORT_BYTES);
    let mut queue = PENDING.lock();
    if queue.limit == CAPACITY {
        for addr in (address..address + REPORT_BYTES).step_by(IDLE_BYTES) {
            let _ = hint(addr).compare_exchange(addr, EMPTY, Ordering::Relaxed, Ordering::Relaxed);
        }
    }
    let tail = (queue.head + queue.len) % CAPACITY;
    queue.blocks[tail] = address;
    queue.len += 1;
    if queue.len == 1 {
        let notify = queue.notify.unwrap();
        drop(queue);
        notify(guard);
    }
}

/// A removed buddy block that the allocator cannot reuse until this token is dropped.
///
/// The reporter must retain it until the device returns the descriptor.
pub struct ReservedBlock(Paddr, usize);

impl ReservedBlock {
    /// Byte length owned exclusively until descriptor completion.
    pub fn bytes(&self) -> usize {
        self.1
    }

    /// Returns the start GPA of the reserved block.
    pub fn address(&self) -> Paddr {
        self.0
    }
}

impl Drop for ReservedBlock {
    fn drop(&mut self) {
        let guard = irq::disable_local();
        TOTAL_FREE_SIZE.add(guard.current_cpu(), self.1);
        pools::return_report(&guard, self.0, self.1);
        PENDING.lock().reserved -= 1;
    }
}

/// Takes a pending block without sleeping. Only the reporting worker calls this.
pub fn take_block() -> Option<ReservedBlock> {
    let mut queue = PENDING.lock();
    if queue.len == 0 {
        return None;
    }
    let address = queue.blocks[queue.head];
    queue.head = (queue.head + 1) % CAPACITY;
    queue.len -= 1;
    Some(ReservedBlock(address, REPORT_BYTES))
}

pub(super) const IDLE_ORDER: BuddyOrder = 6;
const IDLE_BYTES: usize = 4096 << IDLE_ORDER;
const EMPTY: usize = usize::MAX;
const SLOTS: usize = 1024;
const MAX_BLOCKS: usize = 160;
const MAX_SPLIT_BLOCKS: usize = 128;
static SPLIT_PENDING: AtomicBool = AtomicBool::new(false);
static SPLIT_HINTS: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(EMPTY) }; SLOTS];
static IDLE_ENABLED: AtomicBool = AtomicBool::new(false);
static ACTIVITY: AtomicUsize = AtomicUsize::new(0);
// Collisions lose opportunities only. A hint never confers ownership.
static HINTS: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(EMPTY) }; SLOTS];

fn hint(addr: Paddr) -> &'static AtomicUsize {
    &HINTS[addr / IDLE_BYTES % SLOTS]
}

pub(super) fn remember(addr: Paddr, order: BuddyOrder) {
    if !IDLE_ENABLED.load(Ordering::Acquire) {
        return;
    }
    let base = addr & !(IDLE_BYTES - 1);
    let bytes = super::chunk::size_of_order(order).min(REPORT_BYTES);
    for address in (base..base + bytes).step_by(IDLE_BYTES) {
        hint(address).store(address, Ordering::Relaxed);
    }
    note_candidate();
}

pub(super) fn remember_split(addr: Paddr) {
    if !IDLE_ENABLED.load(Ordering::Acquire) || ostd::cpu::num_cpus() < 2 {
        return;
    }
    let base = addr & !(IDLE_BYTES - 1);
    SPLIT_HINTS[base / IDLE_BYTES % SLOTS].store(base, Ordering::Relaxed);
    SPLIT_PENDING.store(true, Ordering::Relaxed);
    note_candidate();
}

fn note_candidate() {
    if ACTIVITY.fetch_add(1, Ordering::Release) == 0 {
        let guard = irq::disable_local();
        let notify = PENDING.lock().notify.unwrap();
        notify(&guard);
    }
}

// Small frees can keep a job busy long after its last complete buddy merged.
pub(super) fn note_free() {
    if ACTIVITY.load(Ordering::Relaxed) != 0 {
        let _ = ACTIVITY.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            (n != 0).then_some(n.wrapping_add(1))
        });
    }
}

/// Snapshot of pending idle work. Zero means the worker can sleep indefinitely.
pub fn idle_activity() -> usize {
    ACTIVITY.load(Ordering::Acquire)
}

/// Single-consumer cursor. Each quiet interval admits at most one table pass.
#[derive(Default)]
pub struct IdleSweep {
    cursor: usize,
    split_cursor: usize,
    split_pass: bool,
    follow_up: bool,
    remaining: usize,
    budget: usize,
}

impl IdleSweep {
    /// Whether a completed ordinary pass has split candidates to check
    /// after one more quiet interval. No timer is needed otherwise.
    pub fn needs_follow_up(&self) -> bool {
        self.follow_up && self.remaining == 0
    }

    /// Start a pass only if the pending generation is unchanged. Call after
    /// a quiet interval with no immediate report waiting.
    pub fn begin(&mut self, observed: usize) -> bool {
        if (observed == 0 && !self.needs_follow_up())
            || ACTIVITY
                .compare_exchange(observed, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return false;
        }
        self.remaining = SLOTS;
        self.split_pass = observed == 0;
        self.follow_up = !self.split_pass && SPLIT_PENDING.swap(false, Ordering::Relaxed);
        self.budget = if self.split_pass {
            MAX_SPLIT_BLOCKS
        } else {
            MAX_BLOCKS
        };
        true
    }

    /// Called only by the reporting thread. The predicate may yield and runs
    /// outside allocator locks. Stop on pressure or foreground work and retain
    /// the returned block until the device completes the descriptor.
    pub fn next_block(&mut self, idle: impl Fn() -> bool) -> Option<ReservedBlock> {
        while self.remaining != 0 && self.budget != 0 {
            let (hints, cursor) = if self.split_pass {
                (&SPLIT_HINTS, &mut self.split_cursor)
            } else {
                (&HINTS, &mut self.cursor)
            };
            let slot = &hints[*cursor];
            *cursor = (*cursor + 1) % SLOTS;
            self.remaining -= 1;
            if slot.load(Ordering::Relaxed) == EMPTY {
                continue;
            }
            if idle_activity() != 0 || !idle() {
                break;
            }
            let guard = irq::disable_local();
            {
                let mut queue = PENDING.lock();
                if queue.reserved != 0 || super::load_total_free_size() < 4 * REPORT_BYTES {
                    break;
                }
                queue.reserved += 1;
            }
            // Never acquire a pool while holding the report queue lock.
            let addr = slot.swap(EMPTY, Ordering::Relaxed);
            let claimed = addr != EMPTY
                && if self.split_pass {
                    pools::claim_split(addr)
                } else {
                    pools::claim_idle(addr)
                };
            if claimed {
                TOTAL_FREE_SIZE.sub(guard.current_cpu(), IDLE_BYTES);
                self.budget -= 1;
                return Some(ReservedBlock(addr, IDLE_BYTES));
            }
            PENDING.lock().reserved -= 1;
        }
        if self.remaining != 0 && self.budget != 0 {
            self.follow_up = false;
        }
        self.remaining = 0;
        None
    }
}
