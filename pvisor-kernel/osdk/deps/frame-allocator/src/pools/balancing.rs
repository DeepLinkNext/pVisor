// SPDX-License-Identifier: MPL-2.0

//! Controlling the balancing between CPU-local free pools and the global free pool.

use ostd::cpu::num_cpus;

use super::{BuddyOrder, BuddySet, MAX_LOCAL_BUDDY_ORDER, OnDemandGlobalLock, lesser_order_of};

use crate::chunk::{size_of_order, split_to_order};

/// Controls the expected size of cache for each CPU-local free pool.
///
/// The expected size will be the size of `GLOBAL_POOL` divided by the number
/// of the CPUs, and then divided by this constant.
const CACHE_EXPECTED_PORTION: usize = 2;

/// Returns the expected size of cache for each CPU-local free pool.
///
/// It depends on the size of the global free pool.
fn cache_expected_size(global_size: usize) -> usize {
    global_size / num_cpus() / CACHE_EXPECTED_PORTION
}

/// Controls the minimal size of cache for each CPU-local free pool.
///
/// The minimal will be the expected size divided by this constant.
const CACHE_MINIMAL_PORTION: usize = 8;

/// Returns the minimal size of cache for each CPU-local free pool.
///
/// It depends on the size of the global free pool.
fn cache_minimal_size(global_size: usize) -> usize {
    cache_expected_size(global_size) / CACHE_MINIMAL_PORTION
}

/// Controls the maximal size of cache for each CPU-local free pool.
///
/// The maximal will be the expected size multiplied by this constant.
const CACHE_MAXIMAL_MULTIPLIER: usize = 2;

/// Returns the maximal size of cache for each CPU-local free pool.
///
/// It depends on the size of the global free pool.
fn cache_maximal_size(global_size: usize) -> usize {
    cache_expected_size(global_size) * CACHE_MAXIMAL_MULTIPLIER
}

/// Balances a local cache and the global free pool.
pub(super) fn balance(
    local: &mut BuddySet<MAX_LOCAL_BUDDY_ORDER>,
    global: &mut OnDemandGlobalLock,
) {
    let global_size = global.get_global_size();

    let minimal_local_size = cache_minimal_size(global_size);
    let expected_local_size = cache_expected_size(global_size);
    let maximal_local_size = cache_maximal_size(global_size);

    let local_size = local.total_size();

    if local_size >= maximal_local_size {
        // Move local frames to the global pool.
        if local_size == 0 {
            return;
        }

        let expected_removal = local_size - expected_local_size;
        if let Some(order) = lesser_order_of(expected_removal) {
            balance_to(local, &mut *global.get(), order);
        }
    } else if local_size < minimal_local_size {
        // Move global frames to the local pool.
        if global_size == 0 {
            return;
        }

        let expected_allocation = expected_local_size - local_size;
        if let Some(order) = lesser_order_of(expected_allocation) {
            balance_to(&mut *global.get(), local, order);
        }
    }
}

/// Balances from `a` to `b`.
fn balance_to<const MAX_ORDER1: BuddyOrder, const MAX_ORDER2: BuddyOrder>(
    a: &mut BuddySet<MAX_ORDER1>,
    b: &mut BuddySet<MAX_ORDER2>,
    order: BuddyOrder,
) {
    // Only the source loses blocks. Once an order misses, retrying that
    // order cannot help until the pool locks are released.
    let mut remaining = size_of_order(order);
    for current in (order.min(1)..=order).rev() {
        let bytes = size_of_order(current);
        while remaining >= bytes {
            let Some(addr) = a.alloc_chunk(current) else {
                break;
            };
            let target = current.min(MAX_ORDER2 - 1);
            for addr in split_to_order(addr, current, target) {
                b.insert_chunk(addr, target);
            }
            remaining -= bytes;
        }
        if remaining == 0 {
            return;
        }
    }
}

#[cfg(ktest)]
mod test {
    use super::*;
    use crate::test::MockMemoryRegion;
    use ostd::{mm::PAGE_SIZE, prelude::ktest};

    #[ktest]
    fn fragmented_pool_transfers_only_available_pairs() {
        let region = MockMemoryRegion::alloc(16 * PAGE_SIZE);
        let base = region.paddr().next_multiple_of(4 * PAGE_SIZE);
        let mut src = BuddySet::<4>::new_empty();
        let mut dst = BuddySet::<3>::new_empty();
        src.insert_chunk(base, 1);
        src.insert_chunk(base + 4 * PAGE_SIZE, 1);
        src.insert_chunk(base + 8 * PAGE_SIZE, 0);
        balance_to(&mut src, &mut dst, 3);
        assert_eq!(src.total_size(), PAGE_SIZE);
        assert_eq!(dst.total_size(), 4 * PAGE_SIZE);
        balance_to(&mut src, &mut dst, 0);
        assert_eq!(src.total_size(), 0);
        assert_eq!(dst.total_size(), 5 * PAGE_SIZE);
        assert_eq!(dst.alloc_chunk(0), Some(base + 8 * PAGE_SIZE));
        assert!(dst.alloc_chunk(1).is_some());
        assert!(dst.alloc_chunk(1).is_some());
        assert_eq!(dst.total_size(), 0);
    }
}
