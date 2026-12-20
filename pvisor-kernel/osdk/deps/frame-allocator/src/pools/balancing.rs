// SPDX-License-Identifier: MPL-2.0

//! Balancing between CPU-local free pools and the global free pool.

use ostd::{cpu::num_cpus, mm::PAGE_SIZE};

use super::{BuddySet, MAX_LOCAL_BUDDY_ORDER, OnDemandGlobalLock};

// Both pool locks are held with interrupts disabled.
const MAX_TRANSFERS: usize = 8;

pub(super) fn balance(
    local: &mut BuddySet<MAX_LOCAL_BUDDY_ORDER>,
    global: &mut OnDemandGlobalLock,
) {
    let target = global.get_global_size() / PAGE_SIZE / num_cpus() / 2;
    let cached = local.total_size() / PAGE_SIZE;
    if cached > 0 && cached >= target * 2 {
        balance_to(local, global.get(), cached - target);
    } else if cached * 8 < target {
        balance_to(global.get(), local, target - cached);
    }
}

fn balance_to<const SRC: usize, const DST: usize>(
    src: &mut BuddySet<SRC>,
    dst: &mut BuddySet<DST>,
    mut pages: usize,
) {
    let min_order = usize::from(pages > 1 && DST > 1);
    for _ in 0..MAX_TRANSFERS {
        let (Some(limit), Some(largest)) = (pages.checked_ilog2(), src.largest_order()) else {
            break;
        };
        let order = largest.min(limit as usize).min(DST - 1);
        if order < min_order {
            break;
        }
        let addr = src.alloc_chunk(order).unwrap();
        dst.insert_chunk(addr, order);
        pages -= 1 << order;
    }
}

#[cfg(ktest)]
mod test {
    use ostd::{mm::HasPaddr, prelude::ktest};

    use super::*;
    use crate::test::MockMemoryRegion;

    #[ktest]
    fn fragmented_pool_transfers_only_available_pairs() {
        let region = MockMemoryRegion::alloc(16 * PAGE_SIZE);
        let base = region.paddr().next_multiple_of(4 * PAGE_SIZE);
        let mut src = BuddySet::<4>::new_empty();
        let mut dst = BuddySet::<3>::new_empty();
        src.insert_chunk(base, 1);
        src.insert_chunk(base + 4 * PAGE_SIZE, 1);
        src.insert_chunk(base + 8 * PAGE_SIZE, 0);
        balance_to(&mut src, &mut dst, 8);
        assert_eq!(src.total_size(), PAGE_SIZE);
        assert_eq!(dst.total_size(), 4 * PAGE_SIZE);
        balance_to(&mut src, &mut dst, 1);
        assert_eq!(src.total_size(), 0);
        assert_eq!(dst.total_size(), 5 * PAGE_SIZE);
        assert_eq!(dst.alloc_chunk(0), Some(base + 8 * PAGE_SIZE));
        assert!(dst.alloc_chunk(1).is_some());
        assert!(dst.alloc_chunk(1).is_some());
        assert_eq!(dst.total_size(), 0);
    }

    #[ktest]
    fn bounded_transfer() {
        let size = 16 * PAGE_SIZE;
        let region = MockMemoryRegion::alloc(size * 2);
        let addr = region.paddr().next_multiple_of(size);
        let mut src = BuddySet::<5>::new_empty();
        let mut dst = BuddySet::<1>::new_empty();
        src.insert_chunk(addr, 4);
        balance_to(&mut src, &mut dst, 0);
        assert_eq!(src.largest_order(), Some(4));
        balance_to(&mut src, &mut dst, 16);
        assert_eq!(dst.total_size(), MAX_TRANSFERS * PAGE_SIZE);
        assert_eq!(src.total_size() + dst.total_size(), size);
        dst.drain_into(&mut src);
        assert_eq!(dst.largest_order(), None);
        assert_eq!(src.alloc_chunk(usize::MAX), None);
        assert_eq!(src.alloc_chunk(4), Some(addr));
    }
}
