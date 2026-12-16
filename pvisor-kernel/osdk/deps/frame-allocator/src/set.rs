// SPDX-License-Identifier: MPL-2.0

use ostd::mm::{HasPaddr, Paddr, frame::linked_list::LinkedList};

use crate::chunk::{BuddyOrder, FreeChunk, FreeHeadMeta, size_of_order};

/// A set of free buddy chunks.
pub(crate) struct BuddySet<const MAX_ORDER: BuddyOrder> {
    /// The sum of the sizes of all free chunks.
    total_size: usize,
    // Bit i is set exactly when lists[i] contains a free chunk.
    non_empty: u32,
    /// The lists of free buddy chunks for each orders.
    lists: [LinkedList<FreeHeadMeta>; MAX_ORDER],
}

impl<const MAX_ORDER: BuddyOrder> BuddySet<MAX_ORDER> {
    /// Creates a new empty set of free lists.
    pub(crate) const fn new_empty() -> Self {
        assert!(MAX_ORDER > 0 && MAX_ORDER <= u32::BITS as usize);
        Self {
            total_size: 0,
            non_empty: 0,
            lists: [const { LinkedList::new() }; MAX_ORDER],
        }
    }

    /// Gets the total size of free chunks.
    pub(crate) fn total_size(&self) -> usize {
        self.total_size
    }

    pub(crate) fn drain_into<const DEST_ORDER: BuddyOrder>(
        &mut self,
        dest: &mut BuddySet<DEST_ORDER>,
    ) {
        assert!(DEST_ORDER >= MAX_ORDER);
        for (order, list) in self.lists.iter_mut().enumerate().rev() {
            while let Some(head) = list.pop_front() {
                let addr = head.paddr();
                head.reset_as_unused();
                dest.insert_chunk(addr, order);
            }
        }
        self.total_size = 0;
        self.non_empty = 0;
    }

    pub(crate) fn largest_order(&self) -> Option<BuddyOrder> {
        self.non_empty.checked_ilog2().map(|order| order as usize)
    }

    fn push(&mut self, chunk: FreeChunk) {
        let order = chunk.order();
        self.lists[order].push_front(chunk.into_unique_head());
        self.non_empty |= 1 << order;
    }

    /// Inserts a free chunk into the set.
    pub(crate) fn insert_chunk(&mut self, addr: Paddr, order: BuddyOrder) -> (Paddr, BuddyOrder) {
        debug_assert!(order < MAX_ORDER);

        let inserted_size = size_of_order(order);
        let mut chunk = FreeChunk::from_unused(addr, order);

        let order = chunk.order();
        // Coalesce the chunk with its buddy whenever possible.
        for (i, list) in self.lists.iter_mut().enumerate().skip(order) {
            if i + 1 >= MAX_ORDER {
                // The chunk is already the largest one.
                break;
            }
            let buddy_addr = chunk.buddy();
            let Some(mut cursor) = list.cursor_mut_at(buddy_addr) else {
                // The buddy is not in this free list, so we can't coalesce.
                break;
            };
            let taken = cursor.take_current().unwrap();
            debug_assert_eq!(buddy_addr, taken.paddr());
            if list.is_empty() {
                self.non_empty &= !(1 << i);
            }
            chunk = chunk.merge_free(FreeChunk::from_free_head(taken));
        }
        // Insert the coalesced chunk into the free lists.
        let order = chunk.order();
        let base = chunk.addr();
        self.push(chunk);

        self.total_size += inserted_size;
        (base, order)
    }

    pub(crate) fn fragment_at(&mut self, address: Paddr) -> Option<BuddyOrder> {
        (0..crate::free_report::IDLE_ORDER).find(|&order| self.lists[order].contains(address))
    }

    // Both pools must stay locked through validation and removal. A missing
    // head can belong to an allocated page, another pool, or a larger buddy.
    pub(crate) fn try_reserve_split(
        &mut self,
        other: &mut Self,
        address: Paddr,
        target: BuddyOrder,
    ) -> bool {
        use crate::free_report::IDLE_ORDER;

        assert!(target <= IDLE_ORDER);
        let end = address + size_of_order(target);
        debug_assert_eq!(address % size_of_order(target), 0);
        let mut cursor = address;
        let mut plan = [(false, 0u8); 1 << IDLE_ORDER];
        let mut count = 0;
        let mut owners = 0;
        while cursor < end {
            let (second, order) = if let Some(order) = self.fragment_at(cursor) {
                owners |= 1;
                (false, order)
            } else if let Some(order) = other.fragment_at(cursor) {
                owners |= 2;
                (true, order)
            } else {
                return false;
            };
            plan[count] = (second, order as u8);
            count += 1;
            cursor += size_of_order(order);
        }
        if owners != 3 || cursor != end {
            return false;
        }
        cursor = address;
        for &(second, order) in &plan[..count] {
            let pool = if second { &mut *other } else { &mut *self };
            let order = order as BuddyOrder;
            pool.reserve_chunk_at(cursor, order, cursor, order);
            cursor += size_of_order(order);
        }
        true
    }

    pub(crate) fn try_reserve_at(&mut self, address: Paddr, target: BuddyOrder) -> bool {
        debug_assert_eq!(address % size_of_order(target), 0);
        for order in target..MAX_ORDER {
            let base = address & !(size_of_order(order) - 1);
            if self.lists[order].contains(base) {
                self.reserve_chunk_at(base, order, address, target);
                return true;
            }
        }
        false
    }

    pub(crate) fn reserve_chunk_at(
        &mut self,
        base: Paddr,
        mut order: BuddyOrder,
        address: Paddr,
        target: BuddyOrder,
    ) {
        let head = self.lists[order]
            .cursor_mut_at(base)
            .unwrap()
            .take_current()
            .unwrap();
        if self.lists[order].is_empty() {
            self.non_empty &= !(1 << order);
        }
        let mut chunk = FreeChunk::from_free_head(head);
        while order > target {
            order -= 1;
            let (left, right) = chunk.split_free();
            let (keep, free) = if address < right.addr() {
                (left, right)
            } else {
                (right, left)
            };
            self.push(free);
            chunk = keep;
        }
        debug_assert_eq!(chunk.addr(), address);
        chunk.into_unique_head().reset_as_unused();
        self.total_size -= size_of_order(target);
    }

    /// Allocates a chunk from the set.
    ///
    /// The function will choose and remove a buddy chunk of the given order
    /// from the set. The address of the chunk will be returned.
    pub(crate) fn alloc_chunk(&mut self, order: BuddyOrder) -> Option<Paddr> {
        self.alloc_up_to(order, order).map(|(addr, _)| addr)
    }

    /// Prefer the smallest usable buddy, splitting only above the refill limit.
    pub(crate) fn alloc_up_to(
        &mut self,
        min: BuddyOrder,
        max: BuddyOrder,
    ) -> Option<(Paddr, BuddyOrder)> {
        debug_assert!(min <= max);
        if min >= MAX_ORDER {
            return None;
        }
        let available = self.non_empty & (u32::MAX << min);
        if available == 0 {
            return None;
        }
        let found = available.trailing_zeros() as usize;
        let order = found.min(max);
        let head = self.lists[found].pop_front().unwrap();
        if self.lists[found].is_empty() {
            self.non_empty &= !(1 << found);
        }
        let mut chunk = FreeChunk::from_free_head(head);

        // Split the chunk.
        while chunk.order() > order {
            let (left, right) = chunk.split_free();
            self.push(right);
            chunk = left;
        }

        let allocated_size = size_of_order(order);

        self.total_size -= allocated_size;

        // The remaining chunk is the one we want.
        let head_frame = chunk.into_unique_head();
        let paddr = head_frame.paddr();
        head_frame.reset_as_unused(); // It will "drop" the frame without up-calling us.
        Some((paddr, order))
    }
}

#[cfg(ktest)]
mod test {
    use super::*;
    use crate::test::MockMemoryRegion;
    use ostd::prelude::ktest;

    #[ktest]
    fn short_refills_preserve_contiguous_buddies() {
        let size = size_of_order(5);
        let region = MockMemoryRegion::alloc(3 * size);
        let base = region.paddr().next_multiple_of(size);
        let mut pool = BuddySet::<6>::new_empty();
        pool.insert_chunk(base, 5);
        pool.insert_chunk(base + size, 0);
        pool.insert_chunk(base + size + size_of_order(2), 2);
        assert_eq!(
            pool.alloc_up_to(1, 4),
            Some((base + size + size_of_order(2), 2))
        );
        assert_eq!(pool.alloc_up_to(0, 3), Some((base + size, 0)));
        assert_eq!(pool.alloc_chunk(5), Some(base));
        assert_eq!(pool.total_size(), 0);
    }

    #[ktest]
    fn split_report_requires_complete_coverage() {
        use crate::free_report::IDLE_ORDER;

        let size = size_of_order(IDLE_ORDER);
        let region = MockMemoryRegion::alloc(2 * size);
        let addr = region.paddr().next_multiple_of(size);
        let mut left = BuddySet::<8>::new_empty();
        let mut right = BuddySet::<8>::new_empty();
        let page = size_of_order(0);
        for i in 0..(size / page - 1) {
            let pool = if i % 2 == 0 { &mut left } else { &mut right };
            pool.insert_chunk(addr + i * page, 0);
        }
        assert!(!left.try_reserve_split(&mut right, addr, IDLE_ORDER));
        assert_eq!(left.total_size() + right.total_size(), size - page);
        right.insert_chunk(addr + size - page, 0);
        assert!(right.try_reserve_split(&mut left, addr, IDLE_ORDER));
        assert_eq!(left.total_size() + right.total_size(), 0);
        assert!(!left.try_reserve_split(&mut right, addr, IDLE_ORDER));
        left.insert_chunk(addr, IDLE_ORDER);
        assert!(!left.try_reserve_split(&mut right, addr, IDLE_ORDER));
        assert_eq!(left.alloc_chunk(IDLE_ORDER), Some(addr));
    }

    #[ktest]
    fn partial_report_preserves_adjacent_buddy() {
        use crate::free_report::FINE_ORDER;
        let bytes = size_of_order(FINE_ORDER);
        let region = MockMemoryRegion::alloc(4 * bytes);
        let base = region.paddr().next_multiple_of(2 * bytes);
        let mut a = BuddySet::<8>::new_empty();
        let mut b = BuddySet::<8>::new_empty();
        a.insert_chunk(base, FINE_ORDER - 1);
        b.insert_chunk(base + bytes, FINE_ORDER);
        assert!(!a.try_reserve_split(&mut b, base, FINE_ORDER));
        assert_eq!(a.total_size(), bytes / 2);
        b.insert_chunk(base + bytes / 2, FINE_ORDER - 1);
        assert!(a.try_reserve_split(&mut b, base, FINE_ORDER));
        assert_eq!(a.total_size(), 0);
        assert_eq!(b.alloc_chunk(FINE_ORDER), Some(base + bytes));
    }

    #[ktest]
    fn stale_idle_hint_cannot_reclaim_a_reused_block() {
        let size = size_of_order(2);
        let region = MockMemoryRegion::alloc(2 * size);
        let addr = region.paddr().next_multiple_of(size);
        let mut pool = BuddySet::<3>::new_empty();
        pool.insert_chunk(addr, 2);
        let upper = addr + size / 2;
        assert!(pool.try_reserve_at(upper, 1));
        assert_eq!(pool.total_size(), size / 2);
        assert!(!pool.try_reserve_at(upper, 1));
        assert!(!pool.try_reserve_at(addr, 2));
        assert_eq!(pool.alloc_chunk(1), Some(addr));
        assert!(!pool.try_reserve_at(addr, 1));
        assert_eq!(pool.total_size(), 0);
    }

    #[ktest]
    fn draining_pools_coalesces_split_buddies() {
        let size = size_of_order(2);
        let region = MockMemoryRegion::alloc(2 * size);
        let addr = region.paddr().next_multiple_of(size);
        let mut left = BuddySet::<2>::new_empty();
        let mut right = BuddySet::<2>::new_empty();
        let mut global = BuddySet::<3>::new_empty();
        left.insert_chunk(addr, 1);
        right.insert_chunk(addr + size_of_order(1), 1);
        left.drain_into(&mut global);
        assert_eq!(global.alloc_chunk(2), None);
        right.drain_into(&mut global);
        assert_eq!(global.alloc_chunk(2), Some(addr));
        assert_eq!(
            left.total_size() + right.total_size() + global.total_size(),
            0
        );
    }

    #[ktest]
    fn buddy_set_insert_alloc() {
        let region_order = 4;
        let region_size = size_of_order(region_order);
        let region = MockMemoryRegion::alloc(region_size);
        let region_start = region.paddr();

        let mut set = BuddySet::<5>::new_empty();
        set.insert_chunk(region_start, region_order);
        assert!(set.total_size() == region_size);

        // Allocating chunks of orders of 0, 0, 1, 2, 3 should be okay.
        let chunk1 = set.alloc_chunk(0).unwrap();
        assert!(set.total_size() == region_size - size_of_order(0));
        let chunk2 = set.alloc_chunk(0).unwrap();
        assert!(set.total_size() == region_size - size_of_order(1));
        let chunk3 = set.alloc_chunk(1).unwrap();
        assert!(set.total_size() == region_size - size_of_order(2));
        let chunk4 = set.alloc_chunk(2).unwrap();
        assert!(set.total_size() == region_size - size_of_order(3));
        let chunk5 = set.alloc_chunk(3).unwrap();
        assert!(set.total_size() == 0);

        // Putting them back should enable us to allocate the original region.
        set.insert_chunk(chunk3, 1);
        assert!(set.total_size() == size_of_order(1));
        set.insert_chunk(chunk1, 0);
        assert!(set.total_size() == size_of_order(0) + size_of_order(1));
        set.insert_chunk(chunk5, 3);
        assert!(set.total_size() == size_of_order(0) + size_of_order(1) + size_of_order(3));
        set.insert_chunk(chunk2, 0);
        assert!(set.total_size() == size_of_order(2) + size_of_order(3));
        set.insert_chunk(chunk4, 2);
        assert!(set.total_size() == size_of_order(4));

        let chunk = set.alloc_chunk(region_order).unwrap();
        assert!(chunk == region_start);
        assert!(set.total_size() == 0);
    }
}
