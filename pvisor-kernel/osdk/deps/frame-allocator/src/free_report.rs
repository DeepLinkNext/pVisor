// SPDX-License-Identifier: MPL-2.0

//! Bounded ownership transfer of free buddy blocks to a page reporter.

use alloc::vec::Vec;
use core::{
    sync::atomic::{AtomicUsize, Ordering},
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
/// Use a bounded backlog for bursty frees in root WAL guests. Only one
/// descriptor chain is in flight at a time. The worker must have access to
/// the boot map and heap. A bitmap allocation failure disables idle scans.
pub fn enable(notify: Notifier, backlog: bool) {
    // Allocate once in worker context, before taking any allocator or queue lock.
    let bitmap = backlog.then(allocate_hints);
    let mut queue = PENDING.lock();
    assert!(queue.notify.is_none());
    queue.notify = Some(notify);
    queue.limit = if backlog { CAPACITY } else { 1 };
    if let Some(bitmap) = bitmap {
        HINTS.call_once(|| bitmap);
    }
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
    let (index, mask) = region_mask(address, REPORT_BYTES);
    if let Some(word) = hints().get(index) {
        word.fetch_and(!mask, Ordering::Relaxed);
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
const HALF_ORDER: BuddyOrder = FINE_ORDER - 1;
const HALF_BYTES: usize = FINE_BYTES / 2;
const WORD_BITS: usize = usize::BITS as usize;
const BURST: usize = (4 << 20) / IDLE_BYTES;
const SLICE_BYTES: usize = 40 << 20;
const HALF_BLOCKS: usize = (4 << 20) / HALF_BYTES;
static ACTIVITY: AtomicUsize = AtomicUsize::new(0);
static HINTS: spin::Once<Vec<AtomicUsize>> = spin::Once::new();

fn allocate_hints() -> Vec<AtomicUsize> {
    let end = ostd::boot::boot_info()
        .memory_regions
        .iter()
        .filter(|region| region.typ().is_physical())
        .map(|region| region.end())
        .max()
        .unwrap_or(0);
    let words = end.div_ceil(IDLE_BYTES * WORD_BITS);
    let mut hints = Vec::new();
    if hints.try_reserve_exact(words).is_ok() {
        hints.resize_with(words, || AtomicUsize::new(0));
    }
    hints
}

fn hints() -> &'static [AtomicUsize] {
    HINTS.get().map_or(&[], Vec::as_slice)
}

// A naturally aligned buddy spans at most eight regions in one bitmap word.
fn region_mask(addr: Paddr, bytes: usize) -> (usize, usize) {
    let region = addr / IDLE_BYTES;
    let count = bytes.clamp(IDLE_BYTES, REPORT_BYTES) / IDLE_BYTES;
    (
        region / WORD_BITS,
        ((1 << count) - 1) << (region % WORD_BITS),
    )
}

pub(super) fn remember(addr: Paddr, order: BuddyOrder) {
    let (index, mask) = region_mask(addr, super::chunk::size_of_order(order));
    if let Some(word) = hints().get(index) {
        word.fetch_or(mask, Ordering::Relaxed);
        note_candidate();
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

/// Quiet interval before starting or resuming a slice. The worker rechecks
/// activity and idleness after the wait. Counting bits never consumes hints.
pub fn quiet_interval() -> Duration {
    if super::load_total_free_size() >= 4 * REPORT_BYTES && has_burst(hints()) {
        Duration::from_millis(5)
    } else {
        Duration::from_millis(200)
    }
}

fn has_burst(words: &[AtomicUsize]) -> bool {
    let mut count = 0;
    for word in words {
        count += word.load(Ordering::Relaxed).count_ones() as usize;
        if count >= BURST {
            return true;
        }
    }
    false
}

// Advance past the selected bit even when a producer immediately sets it again.
// Only immediate reservations can concurrently clear a bit.
fn take_region(words: &[AtomicUsize], cursor: &mut usize) -> Option<Paddr> {
    let end = words.len() * WORD_BITS;
    if end == 0 {
        return None;
    }
    let mut remaining = end;
    while remaining != 0 {
        let word = &words[*cursor / WORD_BITS];
        let offset = *cursor % WORD_BITS;
        let span = remaining.min(WORD_BITS - offset);
        let bits = word.load(Ordering::Relaxed) >> offset;
        let skip = (bits.trailing_zeros() as usize).min(span);
        let step = (skip + 1).min(span);
        let region = *cursor + skip;
        remaining -= step;
        *cursor = (*cursor + step) % end;
        if skip < span {
            let mask = 1 << (offset + skip);
            if word.fetch_and(!mask, Ordering::Relaxed) & mask != 0 {
                return Some(region * IDLE_BYTES);
            }
        }
    }
    None
}

#[derive(Default)]
struct Budget {
    bytes: usize,
    attempts: usize,
    half_attempts: usize,
    halves: usize,
}

impl Budget {
    fn new(burst: bool) -> Self {
        let halves = if burst { HALF_BLOCKS } else { HALF_BLOCKS / 4 };
        Self {
            bytes: if burst {
                SLICE_BYTES
            } else {
                BURST * IDLE_BYTES
            },
            attempts: if burst { 1024 } else { 256 },
            half_attempts: 2 * halves,
            halves,
        }
    }

    fn admit(&mut self, order: BuddyOrder) -> bool {
        if self.attempts == 0 || super::chunk::size_of_order(order) > self.bytes {
            return false;
        }
        if order == HALF_ORDER {
            if self.half_attempts == 0 || self.halves == 0 {
                return false;
            }
            self.half_attempts -= 1;
        }
        self.attempts -= 1;
        true
    }
}

/// The sole consumer keeps a cursor and at most one unfinished region.
/// Neither the bitmap nor the cursor grants ownership of guest memory.
#[derive(Default)]
pub struct IdleSweep {
    cursor: usize,
    piece: Option<(Paddr, BuddyOrder)>,
    budget: Budget,
    running: bool,
}

impl IdleSweep {
    /// A paused piece needs another quiet interval even without new frees.
    pub fn needs_follow_up(&self) -> bool {
        !self.running && self.piece.is_some()
    }

    /// Start a bounded slice after an uninterrupted quiet interval.
    /// New activity never discards an unfinished piece.
    pub fn begin(&mut self, observed: usize) -> bool {
        if (observed == 0 && !self.needs_follow_up())
            || ACTIVITY
                .compare_exchange(observed, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return false;
        }
        self.budget = Budget::new(has_burst(hints()));
        self.running = true;
        true
    }

    fn advance(&mut self, addr: Paddr, order: BuddyOrder, claimed: bool) {
        let bytes = super::chunk::size_of_order(order);
        if claimed {
            self.budget.bytes -= bytes;
            if order == HALF_ORDER {
                self.budget.halves -= 1;
            }
        }
        self.piece = match (order, claimed) {
            (IDLE_ORDER, false) => Some((addr, FINE_ORDER)),
            (FINE_ORDER, false) => Some((addr, HALF_ORDER)),
            _ => {
                let next = addr + bytes;
                if next % IDLE_BYTES == 0 {
                    None
                } else if next % FINE_BYTES == 0 {
                    Some((next, FINE_ORDER))
                } else {
                    Some((next, HALF_ORDER))
                }
            }
        };
    }

    /// The sole worker owns all `held` earlier tokens in this chain. The idle
    /// predicate may yield and must run outside allocator locks.
    pub fn next_block(&mut self, idle: impl Fn() -> bool, held: usize) -> Option<ReservedBlock> {
        while self.running {
            let Some((addr, order)) = self
                .piece
                .or_else(|| take_region(hints(), &mut self.cursor).map(|addr| (addr, IDLE_ORDER)))
            else {
                self.running = false;
                break;
            };
            self.piece = Some((addr, order));
            if !self.budget.admit(order) || idle_activity() != 0 || !idle() {
                self.running = false;
                break;
            }
            let bytes = super::chunk::size_of_order(order);
            let guard = irq::disable_local();
            {
                let mut queue = PENDING.lock();
                let free = super::load_total_free_size();
                // A chain can now contain all three idle sizes.
                if queue.reserved != held
                    || held >= queue.limit
                    || free < 4 * REPORT_BYTES
                    || held * IDLE_BYTES + bytes > free / 12
                {
                    self.running = false;
                    break;
                }
                queue.reserved += 1;
            }
            // Never acquire a pool while holding the report queue lock.
            let claimed = pools::claim_idle(addr, order)
                || (ostd::cpu::num_cpus() > 1 && pools::claim_split(addr, order));
            self.advance(addr, order, claimed);
            if claimed {
                TOTAL_FREE_SIZE.sub(guard.current_cpu(), bytes);
                return Some(ReservedBlock(addr, bytes));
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
    fn regions_a_gib_apart_and_word_boundaries_are_distinct() {
        let words = [const { AtomicUsize::new(0) }; 66];
        let addresses = [
            0,
            (WORD_BITS - 1) * IDLE_BYTES,
            WORD_BITS * IDLE_BYTES,
            1 << 30,
        ];
        for addr in addresses {
            let (index, mask) = region_mask(addr, HALF_BYTES);
            words[index].fetch_or(mask, Ordering::Relaxed);
        }
        let mut cursor = 0;
        for addr in addresses {
            assert_eq!(take_region(&words, &mut cursor), Some(addr));
        }
        assert_eq!(take_region(&words, &mut cursor), None);
        assert_eq!(take_region(&[], &mut cursor), None);
    }

    #[ktest]
    fn immediate_report_clears_only_its_eight_regions() {
        let words = [AtomicUsize::new(usize::MAX)];
        let (index, mask) = region_mask((WORD_BITS - 8) * IDLE_BYTES, REPORT_BYTES);
        words[index].fetch_and(!mask, Ordering::Relaxed);
        assert_eq!(words[0].load(Ordering::Relaxed), usize::MAX >> 8);
    }

    #[ktest]
    fn cursor_wraps_without_losing_a_repeated_hint() {
        let words = [AtomicUsize::new(3)];
        let mut cursor = 0;
        assert_eq!(take_region(&words, &mut cursor), Some(0));
        words[0].fetch_or(1, Ordering::Relaxed);
        assert_eq!(take_region(&words, &mut cursor), Some(IDLE_BYTES));
        assert_eq!(take_region(&words, &mut cursor), Some(0));
        assert_eq!(take_region(&words, &mut cursor), None);
    }

    #[ktest]
    fn burst_counts_distinct_regions_without_consuming_them() {
        let words = [
            AtomicUsize::new((1 << (BURST - 1)) - 1),
            AtomicUsize::new(0),
        ];
        for _ in 0..64 {
            words[0].fetch_or(1, Ordering::Relaxed);
        }
        assert!(!has_burst(&words));
        words[1].store(1, Ordering::Relaxed);
        assert!(has_burst(&words));
        assert!(has_burst(&words));
        let mut cursor = 0;
        assert_eq!(take_region(&words, &mut cursor), Some(0));
        assert!(!has_burst(&words));
    }

    #[ktest]
    fn coarse_slice_stops_at_the_selected_byte_cap() {
        let mut sweep = IdleSweep::default();
        for burst in [false, true] {
            sweep.budget = Budget::new(burst);
            let blocks = if burst { 160 } else { 16 };
            for i in 0..blocks {
                assert!(sweep.budget.admit(IDLE_ORDER));
                sweep.advance(i * IDLE_BYTES, IDLE_ORDER, true);
                assert!(sweep.piece.is_none());
            }
            assert!(!sweep.budget.admit(IDLE_ORDER));
            assert_eq!(sweep.budget.bytes, 0);
        }
    }

    #[ktest]
    fn fine_pass_visits_each_half_once_and_then_finishes() {
        let mut sweep = IdleSweep {
            budget: Budget::new(true),
            ..Default::default()
        };
        sweep.advance(0, IDLE_ORDER, false);
        for i in 0..4 {
            let addr = i * FINE_BYTES;
            assert_eq!(sweep.piece, Some((addr, FINE_ORDER)));
            sweep.advance(addr, FINE_ORDER, false);
            for half in [addr, addr + HALF_BYTES] {
                assert_eq!(sweep.piece, Some((half, HALF_ORDER)));
                assert!(sweep.budget.admit(HALF_ORDER));
                sweep.advance(half, HALF_ORDER, false);
            }
        }
        assert!(sweep.piece.is_none());
        assert!(!sweep.needs_follow_up());
        assert_eq!(sweep.budget.bytes, SLICE_BYTES);
    }

    #[ktest]
    fn half_cap_preserves_second_half_across_a_quiet_interval() {
        let mut sweep = IdleSweep {
            budget: Budget::new(true),
            ..Default::default()
        };
        sweep.budget.halves = 1;
        assert!(sweep.budget.admit(HALF_ORDER));
        sweep.advance(0, HALF_ORDER, true);
        assert!(!sweep.budget.admit(HALF_ORDER));
        assert!(sweep.needs_follow_up());
        assert!(sweep.begin(0));
        assert_eq!(sweep.piece, Some((HALF_BYTES, HALF_ORDER)));
        assert!(sweep.budget.admit(HALF_ORDER));
        sweep.advance(HALF_BYTES, HALF_ORDER, true);
        assert_eq!(sweep.piece, Some((FINE_BYTES, FINE_ORDER)));
    }

    #[ktest]
    fn interruption_preserves_a_partial_region_without_a_reservation() {
        let mut sweep = IdleSweep {
            cursor: 1,
            piece: Some((HALF_BYTES, HALF_ORDER)),
            budget: Budget::new(false),
            running: true,
        };
        assert!(sweep.next_block(|| false, 0).is_none());
        assert!(sweep.needs_follow_up());
        assert_eq!(sweep.piece, Some((HALF_BYTES, HALF_ORDER)));
        assert_eq!(sweep.cursor, 1);
        assert!(sweep.next_block(|| true, 0).is_none());
    }

    #[ktest]
    fn mixed_claims_charge_actual_bytes_and_skip_claimed_pieces() {
        let mut sweep = IdleSweep {
            budget: Budget::new(false),
            ..Default::default()
        };
        let before = sweep.budget.bytes;
        sweep.advance(0, IDLE_ORDER, false);
        sweep.advance(0, FINE_ORDER, true);
        assert_eq!(sweep.piece, Some((FINE_BYTES, FINE_ORDER)));
        sweep.advance(FINE_BYTES, FINE_ORDER, false);
        sweep.advance(FINE_BYTES, HALF_ORDER, true);
        sweep.advance(FINE_BYTES + HALF_BYTES, HALF_ORDER, false);
        assert_eq!(sweep.piece, Some((2 * FINE_BYTES, FINE_ORDER)));
        assert_eq!(sweep.budget.bytes, before - FINE_BYTES - HALF_BYTES);
    }

    #[ktest]
    fn misses_and_successes_are_bounded_separately() {
        let mut budget = Budget::new(true);
        for _ in 0..2 * HALF_BLOCKS {
            assert!(budget.admit(HALF_ORDER));
        }
        assert!(!budget.admit(HALF_ORDER));
        assert_eq!(budget.halves, HALF_BLOCKS);
        assert_eq!(budget.bytes, SLICE_BYTES);
        assert!(budget.admit(FINE_ORDER));
        budget.attempts = 0;
        assert!(!budget.admit(IDLE_ORDER));
    }
}
