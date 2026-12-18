// SPDX-License-Identifier: MPL-2.0

//! Bounded ownership transfer of free buddy blocks to a page reporter.

use core::{
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Duration,
};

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
pub(super) const FINE_ORDER: BuddyOrder = 4;
const FINE_BYTES: usize = 4096 << FINE_ORDER;
const FINE_BLOCKS: usize = (32 << 20) / FINE_BYTES;
const HALF_ORDER: BuddyOrder = FINE_ORDER - 1;
const HALF_BYTES: usize = FINE_BYTES / 2;
const HALF_BLOCKS: usize = (4 << 20) / HALF_BYTES;
const HALF_ATTEMPTS: usize = 2 * HALF_BLOCKS;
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

/// Quiet interval for the reporting worker when a sweep or follow-up is pending.
/// The hint count is approximate. Recheck activity and idleness after the wait.
pub fn quiet_interval() -> Duration {
    interval_for_hints(&HINTS)
}

fn interval_for_hints(hints: &[AtomicUsize]) -> Duration {
    // Count distinct candidate regions, not frees of the same hot pages.
    const BURST: usize = (4 << 20) / IDLE_BYTES;
    let mut pending = hints
        .iter()
        .filter(|slot| slot.load(Ordering::Relaxed) != EMPTY);
    if pending.nth(BURST - 1).is_some() {
        Duration::from_millis(5)
    } else {
        Duration::from_millis(200)
    }
}

/// Single-consumer cursor. Each generation scans the table in
/// bounded slices, then revisits failed hints once at finer granularity.
#[derive(Default)]
pub struct IdleSweep {
    cursor: usize,
    remaining: usize,
    budget: usize,
    extra: usize,
    deferred: bool,
    fine: bool,
    fine_cursor: usize,
    next_piece: Option<Paddr>,
    halves: HalfBudget,
}

// Keep half-block work local to one fine pass. Failed pool lookups also
// cost time, so bound attempts independently of successful reservations.
#[derive(Default)]
struct HalfBudget {
    next: Option<Paddr>,
    attempts: usize,
    reserved: usize,
}

impl HalfBudget {
    fn split(&mut self, addr: Paddr) {
        debug_assert_eq!(addr % FINE_BYTES, 0);
        self.next = Some(addr);
    }

    fn take(&mut self) -> Option<Paddr> {
        let addr = self.next.take()?;
        if self.attempts == HALF_ATTEMPTS || self.reserved == HALF_BLOCKS {
            return None;
        }
        self.attempts += 1;
        if addr % FINE_BYTES == 0 {
            self.next = Some(addr + HALF_BYTES);
        }
        Some(addr)
    }
}

impl IdleSweep {
    fn can_resume(&self) -> bool {
        self.remaining != 0 && self.budget == 0 && self.extra != 0
    }

    /// Finish the coarse scan before scheduling one optional fine pass.
    pub fn needs_follow_up(&self) -> bool {
        !self.fine
            && (self.can_resume() || (self.deferred && (self.remaining == 0 || self.budget == 0)))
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
            *self = Self {
                cursor: self.cursor,
                fine_cursor: self.cursor,
                remaining: SLOTS,
                extra: MAX_SLICES - 1,
                ..Default::default()
            };
        } else if self.can_resume() {
            self.extra -= 1;
        } else {
            // Only revisit slots already checked at 256 KiB. Keep the main
            // cursor at the first unvisited slot for the next generation.
            self.fine = true;
            self.remaining = SLOTS - self.remaining;
            self.budget = FINE_BLOCKS;
            return true;
        }
        self.budget = BLOCKS_PER_SLICE;
        true
    }

    fn candidate(&mut self) -> Option<Paddr> {
        if let Some(addr) = self.next_piece {
            let next = addr + FINE_BYTES;
            self.next_piece = (next % IDLE_BYTES != 0).then_some(next);
            return Some(addr);
        }
        let cursor = if self.fine {
            &mut self.fine_cursor
        } else {
            &mut self.cursor
        };
        while self.remaining != 0 {
            let slot = &HINTS[*cursor];
            *cursor = (*cursor + 1) % SLOTS;
            self.remaining -= 1;
            if slot.load(Ordering::Relaxed) == EMPTY {
                continue;
            }
            let addr = slot.swap(EMPTY, Ordering::Relaxed);
            if addr != EMPTY {
                if self.fine {
                    self.next_piece = Some(addr + FINE_BYTES);
                }
                return Some(addr);
            }
        }
        None
    }

    fn stop(&mut self) {
        *self = Self {
            cursor: self.cursor,
            ..Default::default()
        };
    }

    /// The sole worker owns all `held` earlier tokens in this chain. The idle
    /// predicate may yield and must run outside allocator locks.
    pub fn next_block(&mut self, idle: impl Fn() -> bool, held: usize) -> Option<ReservedBlock> {
        while self.budget != 0 {
            let (addr, order, bytes) = if let Some(addr) = self.halves.take() {
                (addr, HALF_ORDER, HALF_BYTES)
            } else if self.fine {
                (self.candidate()?, FINE_ORDER, FINE_BYTES)
            } else {
                (self.candidate()?, IDLE_ORDER, IDLE_BYTES)
            };
            if idle_activity() != 0 || !idle() {
                self.stop();
                break;
            }
            let guard = irq::disable_local();
            {
                let mut queue = PENDING.lock();
                let free = super::load_total_free_size();
                // Fine chains can mix 64 and 32 KiB. Charge held tokens at
                // the larger size so a smaller tail cannot bypass the cap.
                let held_bytes = held * bytes.max(FINE_BYTES);
                // Any other reservation belongs to an immediate producer.
                if queue.reserved != held
                    || held >= queue.limit
                    || free < 4 * REPORT_BYTES
                    || held_bytes + bytes > free / 12
                {
                    self.stop();
                    break;
                }
                queue.reserved += 1;
            }
            // Never acquire a pool while holding the report queue lock.
            if pools::claim_idle(addr, order)
                || (ostd::cpu::num_cpus() > 1 && pools::claim_split(addr, order))
            {
                TOTAL_FREE_SIZE.sub(guard.current_cpu(), bytes);
                if order == HALF_ORDER {
                    self.halves.reserved += 1;
                } else {
                    self.budget -= 1;
                }
                return Some(ReservedBlock(addr, bytes));
            }
            PENDING.lock().reserved -= 1;
            // Only split a failed 64 KiB candidate. Each half must pass
            // the normal idle, pressure and ownership checks on its own.
            if order == FINE_ORDER {
                self.halves.split(addr);
            }
            // Never overwrite a newer hint or generate another wakeup.
            if !self.fine
                && hint(addr)
                    .compare_exchange(EMPTY, addr, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
            {
                self.deferred = true;
            }
        }
        None
    }
}

#[cfg(ktest)]
mod test {
    use super::*;
    use ostd::prelude::ktest;

    #[ktest]
    fn quiet_interval_tracks_distinct_hints_without_consuming_them() {
        let hints = [const { AtomicUsize::new(EMPTY) }; 32];
        let interval = || interval_for_hints(&hints).as_millis();
        assert_eq!(interval(), 200);
        for _ in 0..64 {
            hints[0].store(0, Ordering::Relaxed);
        }
        for i in 1..15 {
            hints[i * 2].store(i * 2 * IDLE_BYTES, Ordering::Relaxed);
        }
        assert_eq!(interval(), 200);
        hints[31].store(31 * IDLE_BYTES, Ordering::Relaxed);
        assert_eq!(interval(), 5);
        assert_eq!(interval(), 5);
        hints[0].store(EMPTY, Ordering::Relaxed);
        assert_eq!(interval(), 200);
    }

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

    #[ktest]
    fn half_blocks_are_aligned_and_bounded_even_on_misses() {
        let mut halves = HalfBudget::default();
        for i in 0..HALF_ATTEMPTS / 2 {
            let base = i * FINE_BYTES;
            halves.split(base);
            assert_eq!(halves.take(), Some(base));
            assert_eq!(halves.take(), Some(base + HALF_BYTES));
            assert_eq!(halves.take(), None);
        }
        halves.split(0);
        assert_eq!(halves.take(), None);
    }

    #[ktest]
    fn half_block_cap_stops_mid_pair_and_interruptions_clear_the_tail() {
        let mut sweep = IdleSweep::default();
        sweep.halves.reserved = HALF_BLOCKS - 1;
        sweep.halves.split(0);
        assert_eq!(sweep.halves.take(), Some(0));
        sweep.halves.reserved += 1;
        assert_eq!(sweep.halves.take(), None);
        assert_eq!(sweep.halves.reserved * HALF_BYTES, 4 << 20);
        sweep.halves.split(FINE_BYTES);
        sweep.stop();
        assert_eq!(sweep.halves.take(), None);
        assert_eq!(sweep.halves.attempts, 0);
        assert_eq!(sweep.halves.reserved, 0);
    }

    #[ktest]
    fn fine_pass_only_revisits_the_coarse_prefix_once() {
        let mut sweep = IdleSweep {
            cursor: 2,
            fine_cursor: SLOTS - 1,
            remaining: SLOTS - 3,
            deferred: true,
            ..Default::default()
        };
        assert!(sweep.begin(0));
        assert!(sweep.fine);
        assert_eq!(sweep.remaining, 3);
        assert_eq!(sweep.budget * FINE_BYTES, 32 << 20);
        sweep.next_piece = Some(IDLE_BYTES + FINE_BYTES);
        for i in 1..4 {
            assert_eq!(sweep.candidate(), Some(IDLE_BYTES + i * FINE_BYTES));
        }
        assert!(sweep.next_piece.is_none());
        assert_eq!(sweep.cursor, 2);
        sweep.budget = 0;
        assert!(!sweep.needs_follow_up());
        assert!(!sweep.begin(0));
    }
}
