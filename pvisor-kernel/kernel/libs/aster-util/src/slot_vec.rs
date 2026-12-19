// SPDX-License-Identifier: MPL-2.0

use alloc::vec::Vec;

/// SlotVec is the variant of Vector.
/// It guarantees that the index of one item remains unchanged during adding
/// or deleting other items of the vector.
#[derive(Clone, Debug)]
pub struct SlotVec<T> {
    // The slots to store items.
    slots: Vec<Option<T>>,
    // The number of occupied slots.
    // The i-th slot is occupied if `self.slots[i].is_some()`.
    num_occupied: usize,
    // All slots below this index are occupied. Advance lazily on allocation.
    free_start: usize,
}

impl<T> SlotVec<T> {
    /// New an empty vector.
    pub const fn new() -> Self {
        Self {
            slots: Vec::new(),
            num_occupied: 0,
            free_start: 0,
        }
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            slots: Vec::with_capacity(capacity),
            num_occupied: 0,
            free_start: 0,
        }
    }

    /// Return `true` if the vector contains no items.
    pub fn is_empty(&self) -> bool {
        self.num_occupied == 0
    }

    /// Return the number of items.
    pub fn len(&self) -> usize {
        self.num_occupied
    }

    /// Return the number of slots.
    pub fn slots_len(&self) -> usize {
        self.slots.len()
    }

    /// Get the item at position `idx`.
    ///
    /// Return `None` if `idx` is out of bounds or the item is not exist.
    pub fn get(&self, idx: usize) -> Option<&T> {
        self.slots.get(idx)?.as_ref()
    }

    /// Get the mutable reference of the item at position `idx`.
    ///
    /// Return `None` if `idx` is out of bounds or the item is not exist.
    pub fn get_mut(&mut self, idx: usize) -> Option<&mut T> {
        self.slots.get_mut(idx)?.as_mut()
    }

    /// Insert at the lowest free index.
    pub fn put(&mut self, entry: T) -> usize {
        self.put_in(0..usize::MAX, entry).unwrap()
    }

    /// Insert at the lowest free index in `range`, or return `None` if full.
    pub fn put_in(&mut self, range: core::ops::Range<usize>, entry: T) -> Option<usize> {
        let mut idx = range.start.max(self.free_start);
        while idx < range.end && self.get(idx).is_some() {
            idx += 1;
        }
        if range.start <= self.free_start {
            self.free_start = idx;
        }
        if idx >= range.end {
            return None;
        }
        self.put_at(idx, entry);
        Some(idx)
    }

    /// Put and return the item at position `idx`.
    ///
    /// Return `None` if the item is not exist.
    pub fn put_at(&mut self, idx: usize, item: T) -> Option<T> {
        if idx == self.slots.len() {
            self.slots.push(Some(item));
        } else {
            if idx > self.slots.len() {
                self.slots.resize_with(idx + 1, Default::default);
            }
            if let Some(previous) = self.slots[idx].replace(item) {
                return Some(previous);
            }
        }
        self.num_occupied += 1;
        if self.num_occupied == self.slots.len() {
            self.free_start = self.slots.len();
        } else if idx == self.free_start {
            self.free_start += 1;
        }
        None
    }

    /// Remove and return the item at position `idx`.
    ///
    /// Return `None` if `idx` is out of bounds or the item has been removed.
    pub fn remove(&mut self, idx: usize) -> Option<T> {
        let item = self.slots.get_mut(idx)?.take()?;
        self.num_occupied -= 1;
        self.free_start = self.free_start.min(idx);
        Some(item)
    }

    /// Discard trailing holes without moving occupied slots. Fixed-size device
    /// queues can keep their preallocated storage by using `remove` alone.
    pub fn trim_tail(&mut self) {
        while self.slots.last().is_some_and(Option::is_none) {
            self.slots.pop();
        }
        self.free_start = self.free_start.min(self.slots.len());
        let capacity = self.slots.capacity();
        if capacity >= 256 && self.slots.len() <= capacity / 4 {
            // Closing a file must still succeed if a smaller buffer cannot be allocated.
            let mut smaller = Vec::new();
            if smaller
                .try_reserve_exact((self.slots.len() * 2).max(64))
                .is_ok()
            {
                smaller.append(&mut self.slots);
                self.slots = smaller;
            }
        }
    }

    /// Create an iterator which gives both of the index and the item.
    /// The index may not be continuous.
    pub fn idxes_and_items(&self) -> impl Iterator<Item = (usize, &'_ T)> {
        self.idxes_and_items_from(0)
    }

    /// Iterates over occupied slots at or after `start`, returning their original indices.
    pub fn idxes_and_items_from(&self, start: usize) -> impl Iterator<Item = (usize, &T)> {
        self.slots
            .iter()
            .enumerate()
            .skip(start)
            .filter_map(|(idx, slot)| slot.as_ref().map(|item| (idx, item)))
    }

    /// Create an iterator which just gives the item.
    pub fn iter(&self) -> impl Iterator<Item = &'_ T> {
        self.slots.iter().filter_map(|x| x.as_ref())
    }
}

impl Default for SlotVec<()> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn bounded_insert_and_tail_reclamation() {
        let mut slots = SlotVec::new();
        for i in 0..128 {
            assert_eq!(slots.put(i), i);
        }
        assert_eq!(slots.remove(3), Some(3));
        assert_eq!(slots.remove(100), Some(100));
        assert_eq!(slots.put_in(4..100, 0), None);
        assert_eq!(slots.put_in(4..101, 7), Some(100));
        assert_eq!(slots.put_at(100, 8), Some(7));
        assert_eq!(slots.put(9), 3);
        assert_eq!(slots.put_in(4096..4097, 12), Some(4096));
        assert_eq!(slots.put(10), 128);
        assert_eq!(slots.remove(4096), Some(12));
        assert_eq!(slots.slots_len(), 4097);
        slots.trim_tail();
        assert_eq!(slots.slots_len(), 129);
        assert!(slots.slots.capacity() < 4096);
        assert_eq!(slots.get(100), Some(&8));
        assert_eq!(slots.put(11), 129);
    }
}
