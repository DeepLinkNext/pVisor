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
// producers and in-flight descriptors as well as queued blocks.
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
/// Use a bounded backlog for bursty frees in live-fork guests. Only one
/// descriptor chain is in flight at a time.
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
// One slot per 256 KiB for the first GiB. Larger guests may alias slots.
const SLOTS: usize = 4096;
const BLOCKS_PER_SLICE: usize = (40 << 20) / IDLE_BYTES;
const MAX_SLICES: usize = 4;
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
    // Pool ownership can change before the sweep. Recheck both cases there.
    if ostd::cpu::num_cpus() > 1 {
        remember(addr, 0);
    }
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

/// Single-consumer cursor. Each generation visits at most one table, in
/// bounded slices separated by fresh quiet intervals.
#[derive(Default)]
pub struct IdleSweep {
    cursor: usize,
    remaining: usize,
    budget: usize,
    extra: usize,
}

impl IdleSweep {
    /// Only schedule another timer if the byte cap cut the scan short.
    pub fn needs_follow_up(&self) -> bool {
        self.remaining != 0 && self.budget == 0 && self.extra != 0
    }

    /// Called after a quiet interval. New activity supersedes a continuation.
    pub fn begin(&mut self, observed: usize) -> bool {
        if (observed == 0 && !self.needs_follow_up())
            || ACTIVITY
                .compare_exchange(observed, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return false;
        }
        if observed != 0 {
            self.remaining = SLOTS;
            self.extra = MAX_SLICES - 1;
        } else {
            self.extra -= 1;
        }
        self.budget = BLOCKS_PER_SLICE;
        true
    }

    /// The sole worker owns all `held` earlier tokens in this chain. The idle
    /// predicate may yield and must run outside allocator locks.
    pub fn next_block(&mut self, idle: impl Fn() -> bool, held: usize) -> Option<ReservedBlock> {
        while self.remaining != 0 && self.budget != 0 {
            let slot = &HINTS[self.cursor];
            self.cursor = (self.cursor + 1) % SLOTS;
            self.remaining -= 1;
            if slot.load(Ordering::Relaxed) == EMPTY {
                continue;
            }
            if idle_activity() != 0 || !idle() {
                self.remaining = 0;
                break;
            }
            let guard = irq::disable_local();
            {
                let mut queue = PENDING.lock();
                let free = super::load_total_free_size();
                // Any other reservation belongs to an immediate producer.
                if queue.reserved != held
                    || held >= queue.limit
                    || free < 4 * REPORT_BYTES
                    || (held + 1) * IDLE_BYTES > free / 12
                {
                    self.remaining = 0;
                    break;
                }
                queue.reserved += 1;
            }
            // Never acquire a pool while holding the report queue lock.
            let addr = slot.swap(EMPTY, Ordering::Relaxed);
            if addr != EMPTY
                && (pools::claim_idle(addr)
                    || (ostd::cpu::num_cpus() > 1 && pools::claim_split(addr)))
            {
                TOTAL_FREE_SIZE.sub(guard.current_cpu(), IDLE_BYTES);
                self.budget -= 1;
                return Some(ReservedBlock(addr, IDLE_BYTES));
            }
            PENDING.lock().reserved -= 1;
        }
        None
    }
}

#[cfg(ktest)]
mod test {
    use super::*;
    use ostd::prelude::ktest;

    #[ktest]
    fn idle_continuations_preserve_cursor_and_stop_at_cap() {
        let mut sweep = IdleSweep::default();
        assert!(!sweep.begin(0));
        sweep.remaining = SLOTS;
        sweep.extra = MAX_SLICES - 1;
        for slice in 1..MAX_SLICES {
            // Model a full slice without modifying live allocator state.
            sweep.remaining -= BLOCKS_PER_SLICE;
            sweep.cursor += BLOCKS_PER_SLICE;
            sweep.budget = 0;
            assert!(sweep.begin(0));
            assert_eq!(sweep.budget * IDLE_BYTES, 40 << 20);
            assert_eq!(sweep.cursor, slice * BLOCKS_PER_SLICE);
            assert_eq!(sweep.remaining, SLOTS - sweep.cursor);
            assert!(!sweep.needs_follow_up());
        }
        sweep.budget = 0;
        assert!(!sweep.begin(0));
    }

    #[ktest]
    fn idle_table_end_never_schedules_an_extra_slice() {
        let mut sweep = IdleSweep {
            extra: MAX_SLICES - 1,
            ..Default::default()
        };
        assert!(!sweep.needs_follow_up());
        assert!(!sweep.begin(0));
    }
}
