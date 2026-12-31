// SPDX-License-Identifier: MPL-2.0

mod balancing;

use core::{
    alloc::Layout,
    ops::Range,
    sync::atomic::{AtomicUsize, Ordering},
};

use ostd::{
    cpu::{PinCurrentCpu, all_cpus},
    cpu_local,
    irq::DisabledLocalIrqGuard,
    mm::Paddr,
    sync::{LocalIrqDisabled, SpinLock, SpinLockGuard},
};

use crate::chunk::{BuddyOrder, greater_order_of, size_of_order, split_to_chunks};

use super::set::BuddySet;

/// The global free buddies.
static GLOBAL_POOL: SpinLock<BuddySet<MAX_BUDDY_ORDER>, LocalIrqDisabled> =
    SpinLock::new(BuddySet::new_empty());
/// A snapshot of the total size of the global free buddies, not precise.
static GLOBAL_POOL_SIZE: AtomicUsize = AtomicUsize::new(0);

// Keep one aligned run out of routine cache refills. It remains available to
// every request after ordinary buddies (including remote CPUs) are exhausted.
static CONTIGUOUS: SpinLock<BuddySet<MAX_BUDDY_ORDER>, LocalIrqDisabled> =
    SpinLock::new(BuddySet::new_empty());
static CONTIGUOUS_RANGE: spin::Once<Range<Paddr>> = spin::Once::new();

fn intersection(range: Range<Paddr>, reserve: &Range<Paddr>) -> Option<Range<Paddr>> {
    let start = range.start.max(reserve.start);
    let end = range.end.min(reserve.end);
    (start < end).then_some(start..end)
}

// Check once per release. Cache drains and refill tails contain only ordinary frames.
#[inline]
pub(super) fn return_reserved(
    guard: &DisabledLocalIrqGuard,
    addr: Paddr,
    size: usize,
    reporting: bool,
) -> bool {
    let range = addr..addr + size;
    let Some(part) = CONTIGUOUS_RANGE
        .get()
        .and_then(|r| intersection(range.clone(), r))
    else {
        return false;
    };
    release_split(guard, range, part, reporting);
    true
}

#[cold]
fn release_split(
    guard: &DisabledLocalIrqGuard,
    range: Range<Paddr>,
    part: Range<Paddr>,
    reporting: bool,
) {
    if reporting {
        super::free_report::note_free();
    }
    {
        let mut pool = CONTIGUOUS.lock();
        for (addr, order) in split_to_chunks(part.start, part.len()) {
            // Keep idle hints, but never send the reserve to the immediate backlog.
            insert(&mut pool, addr, order, reporting, false);
        }
    }
    if range != part {
        let ordinary = [
            (range.start, part.start - range.start),
            (part.end, range.end - part.end),
        ];
        dealloc_impl(
            guard,
            ordinary.into_iter().filter(|&(_, size)| size != 0),
            reporting,
        );
    }
}

fn alloc_exact(
    pool: &mut BuddySet<MAX_BUDDY_ORDER>,
    order: BuddyOrder,
    size: usize,
) -> Option<Paddr> {
    let addr = pool.alloc_chunk(order)?;
    for (tail, order) in split_to_chunks(addr + size, size_of_order(order) - size) {
        pool.insert_chunk(tail, order);
    }
    Some(addr)
}

// CPU-local free buddies.
cpu_local! {
    static LOCAL_POOL: SpinLock<BuddySet<MAX_LOCAL_BUDDY_ORDER>, LocalIrqDisabled> =
        SpinLock::new(BuddySet::new_empty());
}

/// Maximum supported order of the buddy system.
///
/// i.e., it is the number of classes of free blocks. It determines the
/// maximum size of each allocation.
///
/// A maximum buddy order of 32 supports up to 4KiB*2^31 = 8 TiB of chunks.
const MAX_BUDDY_ORDER: BuddyOrder = 32;

/// Maximum supported order of the buddy system for CPU-local buddy system.
///
/// Since large blocks are rarely allocated, caching such blocks will lead
/// to much fragmentation.
///
/// Lock guards are also allocated on stack. We can limit the stack usage
/// for common paths in this way.
///
/// A maximum local buddy order of 18 supports up to 4KiB*2^17 = 512 MiB of
/// chunks.
const MAX_LOCAL_BUDDY_ORDER: BuddyOrder = 18;

pub(super) fn alloc(guard: &DisabledLocalIrqGuard, layout: Layout) -> Option<Paddr> {
    if let Some(addr) = try_alloc(guard, layout) {
        return Some(addr);
    }

    let order = greater_order_of(layout.size()).max(greater_order_of(layout.align()));
    if order >= MAX_BUDDY_ORDER {
        return None;
    }
    // Buddies freed on different CPUs cannot coalesce until they share a pool.
    // Take one local lock at a time, always before taking the global lock.
    for cpu in all_cpus() {
        let mut local = LOCAL_POOL.get_on_cpu(cpu).lock();
        let mut global = OnDemandGlobalLock::new();
        let global = global.get();
        local.drain_into(global);
        if let Some(addr) = alloc_exact(global, order, layout.size()) {
            return Some(addr);
        }
    }
    alloc_exact(&mut CONTIGUOUS.lock(), order, layout.size())
}

fn try_alloc(guard: &DisabledLocalIrqGuard, layout: Layout) -> Option<Paddr> {
    let order = greater_order_of(layout.size()).max(greater_order_of(layout.align()));
    allocate(guard, order, order, layout.size(), 1).map(|(addr, _)| addr)
}

pub(super) fn try_refill(
    guard: &DisabledLocalIrqGuard,
    size: usize,
    count: usize,
) -> Option<(Paddr, usize)> {
    allocate(
        guard,
        greater_order_of(size),
        greater_order_of(size * count),
        size,
        count,
    )
}

fn allocate(
    guard: &DisabledLocalIrqGuard,
    min: BuddyOrder,
    max: BuddyOrder,
    size: usize,
    count: usize,
) -> Option<(Paddr, usize)> {
    let mut local = LOCAL_POOL.get_on_cpu(guard.current_cpu()).lock();
    let mut global = OnDemandGlobalLock::new();
    let (addr, order) = local
        .alloc_up_to(min, max)
        .or_else(|| global.get().alloc_up_to(min, max))?;
    let bytes = size_of_order(order);
    let taken = if count == 1 {
        1
    } else {
        (bytes / size).min(count)
    };
    let used = taken * size;
    let remainder = bytes - used;
    if remainder != 0 {
        do_dealloc(
            &mut local,
            &mut global,
            core::iter::once((addr + used, remainder)),
            false,
        );
    }
    balancing::balance(&mut local, &mut global);
    Some((addr, taken))
}

pub(super) fn dealloc_ordinary(
    guard: &DisabledLocalIrqGuard,
    segments: impl Iterator<Item = (Paddr, usize)>,
) {
    super::free_report::note_free();
    dealloc_impl(guard, segments, true);
}

pub(super) fn return_report(guard: &DisabledLocalIrqGuard, addr: Paddr, size: usize) {
    if !return_reserved(guard, addr, size, false) {
        dealloc_impl(guard, [(addr, size)].into_iter(), false);
    }
}

fn dealloc_impl(
    guard: &DisabledLocalIrqGuard,
    segments: impl Iterator<Item = (Paddr, usize)>,
    reporting: bool,
) {
    let mut local_pool = LOCAL_POOL.get_on_cpu(guard.current_cpu()).lock();
    let mut global_pool = OnDemandGlobalLock::new();

    let report = do_dealloc(&mut local_pool, &mut global_pool, segments, reporting);

    balancing::balance(&mut local_pool, &mut global_pool);
    drop(global_pool);
    drop(local_pool);
    if let Some(addr) = report {
        super::free_report::publish(guard, addr);
    }
}

pub(super) fn add_free_memory(_guard: &DisabledLocalIrqGuard, addr: Paddr, size: usize) {
    let mut global_pool = OnDemandGlobalLock::new();

    let global = global_pool.get();
    for (addr, order) in split_to_chunks(addr, size) {
        global.insert_chunk(addr, order);
    }

    // At most 1/64 of available RAM, capped at 64 MiB on 4 KiB pages.
    if CONTIGUOUS_RANGE.get().is_none()
        && let Some(order) = crate::chunk::lesser_order_of(global.total_size() / 64)
        && order >= super::free_report::REPORT_ORDER
        && let Some(base) = global.alloc_chunk(order.min(14))
    {
        let order = order.min(14);
        CONTIGUOUS.lock().insert_chunk(base, order);
        CONTIGUOUS_RANGE.call_once(|| base..base + size_of_order(order));
    }
}

fn do_dealloc(
    local_pool: &mut BuddySet<MAX_LOCAL_BUDDY_ORDER>,
    global_pool: &mut OnDemandGlobalLock,
    segments: impl Iterator<Item = (Paddr, usize)>,
    reporting: bool,
) -> Option<Paddr> {
    let mut report = None;
    segments.for_each(|(addr, size)| {
        split_to_chunks(addr, size).for_each(|(addr, order)| {
            let may_report = reporting && report.is_none();
            let candidate = if order >= MAX_LOCAL_BUDDY_ORDER {
                insert(global_pool.get(), addr, order, reporting, may_report)
            } else {
                insert(local_pool, addr, order, reporting, may_report)
            };
            if candidate.is_some() {
                report = candidate;
            }
        });
    });
    report
}

fn insert<const MAX_ORDER: BuddyOrder>(
    pool: &mut BuddySet<MAX_ORDER>,
    addr: Paddr,
    order: BuddyOrder,
    reporting: bool,
    may_report: bool,
) -> Option<Paddr> {
    use super::free_report::{self, REPORT_BYTES, REPORT_ORDER, try_reserve};
    let (base, merged_order) = pool.insert_chunk(addr, order);
    if may_report && merged_order >= REPORT_ORDER && try_reserve() {
        let address = addr & !(REPORT_BYTES - 1);
        pool.reserve_chunk_at(base, merged_order, address, REPORT_ORDER);
        Some(address)
    } else {
        if reporting && merged_order >= 2 {
            free_report::remember(addr, order);
        }
        None
    }
}

pub(super) fn claim_idle(addr: Paddr, target: BuddyOrder) -> bool {
    if CONTIGUOUS_RANGE.get().is_some_and(|r| r.contains(&addr)) {
        return CONTIGUOUS.lock().try_reserve_at(addr, target);
    }
    for cpu in all_cpus() {
        if LOCAL_POOL
            .get_on_cpu(cpu)
            .lock()
            .try_reserve_at(addr, target)
        {
            return true;
        }
    }
    OnDemandGlobalLock::new().get().try_reserve_at(addr, target)
}

// Find the pool owning the first fragment, then recheck coverage under
// two nonblocking locks in CPU order. Never hold the global lock here.
pub(super) fn claim_split(addr: Paddr, target: BuddyOrder) -> bool {
    let Some(first) = all_cpus().find(|&cpu| {
        LOCAL_POOL
            .get_on_cpu(cpu)
            .try_lock()
            .is_some_and(|mut pool| pool.fragment_at(addr).is_some())
    }) else {
        return false;
    };
    for second in all_cpus().filter(|&cpu| cpu != first) {
        let (lo, hi) = if u32::from(first) < u32::from(second) {
            (first, second)
        } else {
            (second, first)
        };
        let Some(mut left) = LOCAL_POOL.get_on_cpu(lo).try_lock() else {
            continue;
        };
        let Some(mut right) = LOCAL_POOL.get_on_cpu(hi).try_lock() else {
            continue;
        };
        if left.try_reserve_split(&mut right, addr, target) {
            return true;
        }
    }
    false
}

type GlobalLockGuard = SpinLockGuard<'static, BuddySet<MAX_BUDDY_ORDER>, LocalIrqDisabled>;

/// An on-demand guard that locks the global pool when needed.
///
/// It helps to avoid unnecessarily locking the global pool, and also avoids
/// repeatedly locking the global pool when it is needed multiple times.
struct OnDemandGlobalLock {
    guard: Option<GlobalLockGuard>,
}

impl OnDemandGlobalLock {
    fn new() -> Self {
        Self { guard: None }
    }

    fn get(&mut self) -> &mut GlobalLockGuard {
        self.guard.get_or_insert_with(|| GLOBAL_POOL.lock())
    }

    /// Returns the size of the global pool.
    ///
    /// If the global pool is locked, returns the actual size of the global pool.
    /// Otherwise, returns the last snapshot of the global pool size by loading
    /// [`GLOBAL_POOL_SIZE`].
    fn get_global_size(&self) -> usize {
        if let Some(guard) = self.guard.as_ref() {
            guard.total_size()
        } else {
            GLOBAL_POOL_SIZE.load(Ordering::Relaxed)
        }
    }
}

impl Drop for OnDemandGlobalLock {
    fn drop(&mut self) {
        // Updates [`GLOBAL_POOL_SIZE`] if the global pool is locked.
        if let Some(guard) = self.guard.as_ref() {
            GLOBAL_POOL_SIZE.store(guard.total_size(), Ordering::Relaxed);
        }
    }
}

#[cfg(ktest)]
mod test {
    use super::*;
    use crate::test::MockMemoryRegion;
    use ostd::{mm::PAGE_SIZE, prelude::ktest};

    #[ktest]
    fn batched_release_splits_at_both_reserve_boundaries() {
        let reserve = 8..16;
        assert_eq!(intersection(4..8, &reserve), None);
        assert_eq!(intersection(16..17, &reserve), None);
        assert_eq!(intersection(7..9, &reserve), Some(8..9));
        assert_eq!(intersection(15..17, &reserve), Some(15..16));
        assert_eq!(intersection(4..20, &reserve), Some(8..16));
        assert_eq!(intersection(10..11, &reserve), Some(10..11));
    }

    #[ktest]
    fn contiguous_tail_and_individually_returned_frames_coalesce() {
        let block = size_of_order(4);
        let region = MockMemoryRegion::alloc(2 * block);
        let base = region.paddr().next_multiple_of(block);
        let mut pool = BuddySet::new_empty();
        pool.insert_chunk(base, 4);
        let request = 11 * PAGE_SIZE;
        assert_eq!(alloc_exact(&mut pool, 4, request), Some(base));
        assert_eq!(pool.total_size(), block - request);
        assert_eq!(alloc_exact(&mut pool, 4, request), None);
        for addr in (base..base + request).step_by(PAGE_SIZE).rev() {
            pool.insert_chunk(addr, 0);
        }
        assert_eq!(pool.total_size(), block);
        assert_eq!(pool.alloc_chunk(4), Some(base));
        assert_eq!(pool.total_size(), 0);
    }
}
