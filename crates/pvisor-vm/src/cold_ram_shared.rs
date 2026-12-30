//! Physical pool metadata. Only the pager worker changes shared mappings and pins.
use std::{mem::size_of, ops::Range};

const WIDTH: usize = u64::BITS as usize;

fn groups(pages: Range<usize>) -> impl Iterator<Item = (usize, u64)> {
    let first = pages.start / WIDTH;
    let end = if pages.is_empty() {
        first
    } else {
        pages.end.div_ceil(WIDTH)
    };
    (first..end).map(move |group| {
        let base = group * WIDTH;
        let low = pages.start.saturating_sub(base);
        let high = (pages.end - base).min(WIDTH);
        (group, (u64::MAX << low) & (u64::MAX >> (WIDTH - high)))
    })
}

struct Pins<O> {
    mask: u64,
    // Keep object addresses stable and shift at most 63 pointers on insert/remove.
    objects: Vec<Box<O>>,
}

impl<O> Pins<O> {
    fn bytes(&self) -> usize {
        size_of::<Self>() + self.objects.capacity() * size_of::<Box<O>>()
    }

    fn rank(&self, bit: u64) -> usize {
        (self.mask & (bit - 1)).count_ones() as usize
    }

    fn remove(&mut self, bit: u64) -> Box<O> {
        debug_assert_ne!(self.mask & bit, 0);
        self.mask &= !bit;
        self.objects.remove(self.rank(bit))
    }
}

// Whole and partial reports usually have just one deadline per group.
struct Cooling {
    mask: u64,
    latest: u64,
    split: Option<Box<[u64; WIDTH]>>,
}

impl Cooling {
    fn bytes(&self) -> usize {
        size_of::<Self>() + usize::from(self.split.is_some()) * size_of::<[u64; WIDTH]>()
    }

    fn set(&mut self, mask: u64, until: u64) {
        if self.mask & !mask == 0 {
            self.mask = mask;
            self.latest = until;
            self.split = None;
            return;
        }
        self.mask |= mask;
        if self.latest == until && self.split.is_none() {
            return;
        }
        let times = self
            .split
            .get_or_insert_with(|| Box::new([self.latest; WIDTH]));
        let mut bits = mask;
        while bits != 0 {
            times[bits.trailing_zeros() as usize] = until;
            bits &= bits - 1;
        }
        // An overwritten maximum may delay collection, never eligibility.
        self.latest = self.latest.max(until);
    }
}

pub(super) struct Shared<O> {
    initial: u64,
    pins: Vec<Option<Box<Pins<O>>>>,
    cooling: Vec<Option<Box<Cooling>>>,
    active: Vec<usize>,
    next_gc: u64,
    count: usize,
    leaf_bytes: usize,
}

impl<O> Shared<O> {
    pub(super) fn new(pages: usize, initial: u64) -> Self {
        let n = pages.div_ceil(WIDTH);
        Self {
            initial,
            pins: (0..n).map(|_| None).collect(),
            cooling: (0..n).map(|_| None).collect(),
            active: Vec::new(),
            next_gc: 0,
            count: 0,
            leaf_bytes: 0,
        }
    }

    pub(super) fn count(&self) -> usize {
        self.count
    }

    pub(super) fn pinned(&self, index: usize) -> bool {
        self.pins[index / WIDTH]
            .as_ref()
            .is_some_and(|p| p.mask & (1 << (index % WIDTH)) != 0)
    }

    // A batch can contain interleaved hints and background candidates in the same group.
    pub(super) fn prepare(&mut self, indices: &mut [usize]) -> bool {
        indices.sort_unstable();
        for chunk in indices.chunk_by(|a, b| a / WIDTH == b / WIDTH) {
            let group = self.pins[chunk[0] / WIDTH].get_or_insert_with(|| {
                self.leaf_bytes += size_of::<Pins<O>>();
                Box::new(Pins {
                    mask: 0,
                    objects: Vec::new(),
                })
            });
            let added = chunk.iter().fold(0u64, |bits, i| bits | (1 << (i % WIDTH))) & !group.mask;
            let before = group.bytes();
            if group
                .objects
                .try_reserve(added.count_ones() as usize)
                .is_err()
            {
                return false;
            }
            self.leaf_bytes += group.bytes() - before;
        }
        true
    }

    pub(super) fn install(&mut self, index: usize, object: Box<O>) -> Option<Box<O>> {
        let group = self.pins[index / WIDTH]
            .as_mut()
            .expect("prepared pin group");
        let bit = 1u64 << (index % WIDTH);
        let pos = group.rank(bit);
        if group.mask & bit != 0 {
            return Some(std::mem::replace(&mut group.objects[pos], object));
        }
        debug_assert!(group.objects.len() < group.objects.capacity());
        group.objects.insert(pos, object);
        group.mask |= bit;
        self.count += 1;
        None
    }

    pub(super) fn prune(&mut self, indices: &[usize]) {
        for &index in indices {
            let slot = &mut self.pins[index / WIDTH];
            if let Some(group) = slot.take_if(|g| g.mask == 0) {
                self.leaf_bytes -= group.bytes();
            }
        }
    }

    pub(super) fn take(&mut self, index: usize) -> Option<Box<O>> {
        if !self.pinned(index) {
            return None;
        }
        let group = self.pins[index / WIDTH].as_mut().unwrap();
        let obj = group.remove(1 << (index % WIDTH));
        self.count -= 1;
        self.prune(&[index]);
        Some(obj)
    }

    pub(super) fn retire(&mut self, pages: Range<usize>, mut release: impl FnMut(usize, Box<O>)) {
        if self.count == 0 {
            return;
        }
        for (i, mask) in groups(pages) {
            let Some(group) = &mut self.pins[i] else {
                continue;
            };
            let mut bits = mask & group.mask;
            if bits == 0 {
                continue;
            }
            // A contiguous page interval is contiguous in rank order, even with holes.
            let start = group.rank(1 << bits.trailing_zeros());
            let n = bits.count_ones() as usize;
            group.mask &= !bits;
            self.count -= n;
            for object in group.objects.drain(start..start + n) {
                release(i * WIDTH + bits.trailing_zeros() as usize, object);
                bits &= bits - 1;
            }
            if group.mask == 0 {
                self.leaf_bytes -= group.bytes();
                self.pins[i] = None;
            }
        }
    }

    pub(super) fn eligible_at(&self, index: usize) -> u64 {
        let offset = index % WIDTH;
        match &self.cooling[index / WIDTH] {
            Some(c) if c.mask & (1 << offset) != 0 => {
                c.split.as_ref().map_or(c.latest, |times| times[offset])
            }
            _ => self.initial,
        }
    }

    pub(super) fn cool(&mut self, pages: Range<usize>, until: u64) {
        for (i, mask) in groups(pages) {
            match &mut self.cooling[i] {
                Some(c) => {
                    let before = c.bytes();
                    c.set(mask, until);
                    self.leaf_bytes = self.leaf_bytes - before + c.bytes();
                }
                slot => {
                    self.active.push(i);
                    self.leaf_bytes += size_of::<Cooling>();
                    *slot = Some(Box::new(Cooling {
                        mask,
                        latest: until,
                        split: None,
                    }));
                }
            }
        }
    }

    pub(super) fn expire(&mut self, now: u64) {
        // An early report can override the initial one-second deadline.
        if now < self.initial || now < self.next_gc {
            return;
        }
        self.next_gc = now.saturating_add(super::scan::REJECT_RETRY.as_millis() as u64);
        self.active.retain(|&i| {
            if let Some(c) = self.cooling[i].take_if(|c| c.latest <= now) {
                self.leaf_bytes -= c.bytes();
                false
            } else {
                true
            }
        });
    }

    // Heap capacities only. Store objects and allocator overhead are separate.
    pub(super) fn index_bytes(&self) -> usize {
        self.pins.capacity() * size_of::<Option<Box<Pins<O>>>>()
            + self.cooling.capacity() * size_of::<Option<Box<Cooling>>>()
            + self.active.capacity() * size_of::<usize>()
            + self.leaf_bytes
    }

    pub(super) fn report(&self) {
        eprintln!(
            "pvisor-shared-index index_bytes={} pinned_pages={} cooldown_groups={} pid={}",
            self.index_bytes(),
            self.count,
            self.active.len(),
            std::process::id()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    fn empty_eight_gib_scan_keeps_only_directories() {
        let n = 8usize << 18;
        let state = Shared::<[u8; 4096]>::new(n, 812);
        for i in 0..n {
            assert!(!state.pinned(i));
            assert_eq!(state.eligible_at(i), 812);
        }
        assert_eq!(state.index_bytes(), 512 * 1024);
        assert!(state.pins.iter().all(Option::is_none));
        assert!(state.cooling.iter().all(Option::is_none));
        assert_eq!(state.active.capacity(), 0);
    }

    #[rstest]
    fn packed_rank_preserves_ownership_across_replacement_and_partial_retirement() {
        let mut state = Shared::new(130, 0);
        let indices = [63, 65, 5, 64, 127, 0, 129, 20];
        assert!(state.prepare(&mut indices.clone()));
        for i in indices {
            assert!(state.install(i, Box::new(i)).is_none());
        }
        assert_eq!(state.count(), indices.len());
        assert_eq!(state.install(63, Box::new(888)).as_deref(), Some(&63));
        assert_eq!(state.count(), indices.len());
        let mut retired = Vec::new();
        for range in [6..65, 64..127, 9..9] {
            state.retire(range, |i, o| retired.push((i, *o)));
        }
        assert_eq!(retired, [(20, 20), (63, 888), (64, 64), (65, 65)]);
        assert_eq!(state.count(), 4);
        for i in [5, 129, 0, 127] {
            assert_eq!(state.take(i).as_deref(), Some(&i));
            assert!(state.take(i).is_none());
        }
        assert_eq!(state.count(), 0);
        assert!(state.pins.iter().all(Option::is_none));
        assert_eq!(state.leaf_bytes, 0);
    }

    #[rstest]
    fn skipped_publication_reclaims_empty_groups_but_preserves_pins() {
        let mut state = Shared::new(513, 0);
        let mut batch = [512, 4, 64, 5, 510];
        assert!(state.prepare(&mut batch));
        state.install(4, Box::new(30));
        state.prune(&batch);
        assert_eq!(state.pins.iter().flatten().count(), 1);
        assert_eq!(state.take(4).as_deref(), Some(&30));
    }

    #[rstest]
    fn early_report_does_not_reactivate_initial_cooldown() {
        let mut state = Shared::<u8>::new(128, 1000);
        state.cool(63..65, 250);
        state.expire(500);
        assert_eq!(state.eligible_at(62), 1000);
        assert_eq!(state.eligible_at(63), 250);
        assert_eq!(state.eligible_at(64), 250);
        assert_eq!(state.eligible_at(65), 1000);
        state.expire(1000);
        assert!(state.active.is_empty());
    }

    #[rstest]
    fn overlapping_short_and_long_cooldowns_follow_last_write() {
        let mut state = Shared::<u8>::new(519, 0);
        let mut dense = [0; 519];
        for (range, until) in [
            (0..519, 250),
            (12..13, 30000),
            (64..129, 370),
            (12..100, 450),
            (128..512, 700),
            (511..515, 30001),
            (515..515, 31000),
        ] {
            state.cool(range.clone(), until);
            dense[range].fill(until);
            for (index, value) in dense.iter().enumerate() {
                assert_eq!(state.eligible_at(index), *value, "page {index}");
            }
        }
        assert!(state.pins.iter().all(Option::is_none));
        state.expire(1000);
        for (index, value) in dense.iter().enumerate() {
            assert_eq!(state.eligible_at(index) > 1000, *value > 1000);
        }
        state.expire(30001);
        assert!(state.active.is_empty());
        assert!(state.cooling.iter().all(Option::is_none));
        assert_eq!(state.leaf_bytes, 0);
    }

    #[rstest]
    fn aligned_free_reports_do_not_expand_to_per_page_timestamps() {
        let mut state = Shared::new(65536, 0);
        assert!(state.prepare(&mut [72]));
        state.install(72, Box::new(9));
        state.cool(0..65536, 250);
        assert_eq!(state.active.len(), 1024);
        assert!(state.cooling.iter().flatten().all(|c| c.split.is_none()));
        state.expire(250);
        assert!(state.cooling.iter().all(Option::is_none));
        assert_eq!(state.take(72).as_deref(), Some(&9));
    }
}
