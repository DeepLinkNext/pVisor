// SPDX-License-Identifier: MPL-2.0

//! The slab cache that is composed of slabs.

use core::alloc::AllocError;

use ostd::{
    mm::{
        PAGE_SIZE, Paddr,
        frame::linked_list::LinkedList,
        heap::{HeapSlot, Slab, SlabMeta},
    },
    sync::{LocalIrqDisabled, SpinLock, SpinLockGuard},
};

pub(crate) type ClassPool<const SIZE: usize> = SpinLock<SlabCache<SIZE>, LocalIrqDisabled>;
const EXPECTED_EMPTY_SLABS: usize = 4;
const MAX_EMPTY_SLABS: usize = 16;

/// A slab cache.
///
/// A slab cache contains 3 parts:
///  - a list of empty slabs;
///  - a list of partially allocated slabs;
///  - and a list of full slabs.
///
/// So the cache is partially sorted, to allow caching and reusing memory.
pub(crate) struct SlabCache<const SLOT_SIZE: usize> {
    empty: LinkedList<SlabMeta<SLOT_SIZE>>,
    partial: LinkedList<SlabMeta<SLOT_SIZE>>,
    full: LinkedList<SlabMeta<SLOT_SIZE>>,
}

impl<const SLOT_SIZE: usize> SlabCache<SLOT_SIZE> {
    /// Creates a new slab cache.
    pub(crate) const fn new() -> Self {
        Self {
            empty: LinkedList::new(),
            partial: LinkedList::new(),
            full: LinkedList::new(),
        }
    }

    /// Optional per-CPU refills must not allocate frames.
    pub(crate) fn alloc_cached(&mut self) -> Option<HeapSlot> {
        // Try to allocate from the partial slabs first.
        if !self.partial.is_empty() {
            let mut cursor = self.partial.cursor_back_mut();
            let current = cursor.current_meta().unwrap();
            let allocated = current.alloc().unwrap();
            if current.nr_allocated() == current.capacity() {
                self.full.push_front(cursor.take_current().unwrap());
            }
            return Some(allocated);
        }

        // If no partial slab is available, try to get an empty slab.
        let mut slab = self.empty.pop_front()?;
        let allocated = slab.meta_mut().alloc().unwrap();
        self.add_slab(slab);
        Some(allocated)
    }

    /// Keep the guard for a bounded refill, but never hold it across frame
    /// allocation and initialization of the slab's free list.
    pub(crate) fn alloc(
        pool: &ClassPool<SLOT_SIZE>,
    ) -> Result<(HeapSlot, SpinLockGuard<'_, Self, LocalIrqDisabled>), AllocError> {
        let mut cache = pool.lock();
        if let Some(slot) = cache.alloc_cached() {
            return Ok((slot, cache));
        }
        drop(cache);
        let fresh = Self::alloc_slab();
        let mut cache = pool.lock();
        if let Some(slab) = fresh {
            cache.add_slab(slab);
        }
        // Another CPU may have returned slots even if the allocation failed.
        let slot = cache.alloc_cached().ok_or(AllocError)?;
        Ok((slot, cache))
    }

    /// Deallocates a slot into the cache.
    ///
    /// The slot must be allocated from the cache.
    pub(crate) fn dealloc(&mut self, slot: HeapSlot) -> Result<(), AllocError> {
        let which = which_slab(&slot).ok_or_else(|| {
            log::error!("Can't find the slab for the slot");
            AllocError
        })?;

        let mut extracted_slab = None;

        if self.partial.contains(which) {
            extracted_slab = self.partial.cursor_mut_at(which).unwrap().take_current();
        } else if self.full.contains(which) {
            extracted_slab = self.full.cursor_mut_at(which).unwrap().take_current();
        }

        let mut slab = extracted_slab.ok_or_else(|| {
            log::error!("Deallocating a slot that is not allocated from the cache");
            AllocError
        })?;

        slab.dealloc(slot)?;

        self.add_slab(slab);

        // If the slab cache has too many empty slabs, free some of them.
        if self.empty.size() > MAX_EMPTY_SLABS {
            while self.empty.size() > EXPECTED_EMPTY_SLABS {
                self.empty.pop_front();
                crate::TOTAL_SLAB_ALLOCATED.sub(PAGE_SIZE);
            }
        }

        Ok(())
    }

    /// Allocates a new slab and accounts for the page it consumes.
    fn alloc_slab() -> Option<Slab<SLOT_SIZE>> {
        let slab = Slab::new().ok()?;
        crate::TOTAL_SLAB_ALLOCATED.add(PAGE_SIZE);
        Some(slab)
    }

    fn add_slab(&mut self, slab: Slab<SLOT_SIZE>) {
        if slab.meta().nr_allocated() == slab.meta().capacity() {
            self.full.push_front(slab);
        } else if slab.meta().nr_allocated() > 0 {
            self.partial.push_back(slab);
        } else {
            self.empty.push_front(slab);
        }
    }
}

impl<const SLOT_SIZE: usize> Drop for SlabCache<SLOT_SIZE> {
    /// Releases all remaining slabs back to the frame allocator and accounts
    /// for the freed pages.
    fn drop(&mut self) {
        for list in [&mut self.empty, &mut self.partial, &mut self.full] {
            while list.pop_front().is_some() {
                crate::TOTAL_SLAB_ALLOCATED.sub(PAGE_SIZE);
            }
        }
    }
}

/// Gets which slab the slot belongs to.
///
/// If the slot size is larger than [`PAGE_SIZE`], it is not from a slab
/// and this function will return `None`.
///
/// `SLOT_SIZE` can be larger than `slot.size()` but not smaller.
fn which_slab(slot: &HeapSlot) -> Option<Paddr> {
    if slot.size() > PAGE_SIZE {
        return None;
    }

    let frame_paddr = slot.paddr() / PAGE_SIZE * PAGE_SIZE;
    Some(frame_paddr)
}
