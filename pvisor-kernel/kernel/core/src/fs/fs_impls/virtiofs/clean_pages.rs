// SPDX-License-Identifier: MPL-2.0

//! Mount-local tracking of refaultable file pages.

use crate::prelude::*;
use smallvec::SmallVec;

const BATCH: usize = 32;
const BLOCK: usize = 128;

/// Keep the FIFO in small blocks. Neither the frame list nor reclaim
/// scratch space should need a single allocation proportional to RAM.
struct Queue<T> {
    blocks: VecDeque<VecDeque<T>>,
    len: usize,
}

impl<T> Queue<T> {
    fn push(&mut self, page: T) -> Result<()> {
        if self.blocks.back().is_none_or(|block| block.len() == BLOCK) {
            let mut block = VecDeque::new();
            block.try_reserve_exact(BLOCK).map_err(|_| Errno::ENOMEM)?;
            self.blocks.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
            self.blocks.push_back(block);
        }
        self.blocks.back_mut().unwrap().push_back(page);
        self.len += 1;
        Ok(())
    }

    fn take(&mut self, count: usize) -> SmallVec<[T; BATCH]> {
        let mut pages = SmallVec::new();
        for _ in 0..count.min(BATCH).min(self.len) {
            let block = self.blocks.front_mut().unwrap();
            pages.push(block.pop_front().unwrap());
            if block.is_empty() {
                self.blocks.pop_front();
            }
            self.len -= 1;
        }
        pages
    }
}

pub(super) struct CleanPages<T> {
    budget: usize,
    reserve: usize,
    queue: Mutex<Queue<T>>,
}

impl<T> CleanPages<T> {
    pub(super) fn new() -> Self {
        let ram = crate::vm::mem_total();
        Self {
            budget: ram / 8 / PAGE_SIZE,
            reserve: ram / 16,
            queue: Mutex::new(Queue {
                blocks: VecDeque::new(),
                len: 0,
            }),
        }
    }

    pub(super) fn remember(
        &self,
        pages: impl ExactSizeIterator<Item = T>,
        mut reclaim: impl FnMut(&T) -> bool,
    ) -> Result<()> {
        let free = osdk_frame_allocator::load_total_free_size();
        let deficit = self.reserve.saturating_sub(free).div_ceil(PAGE_SIZE);
        let mut queue = self.queue.lock();
        // Bound work per admission, even when every candidate is busy.
        let attempts = (queue.len + pages.len())
            .saturating_sub(self.budget)
            .max(deficit)
            .min(pages.len() + BATCH)
            .min(queue.len);
        let mut left = attempts;
        while left != 0 {
            let mut candidates = queue.take(left);
            if candidates.is_empty() {
                break;
            }
            left -= candidates.len();
            drop(queue);
            // A VMO may need reverse-map and page locks. Never hold the
            // admission mutex across unmap, a TLB flush or an inode drop.
            candidates.retain(|candidate| !reclaim(candidate));
            queue = self.queue.lock();
            for page in candidates {
                queue.push(page)?;
            }
        }
        for page in pages {
            queue.push(page)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reclaim_is_bounded_and_rotates_busy_pages() {
        let cache = CleanPages {
            budget: BLOCK * 2,
            reserve: 0,
            queue: Mutex::new(Queue {
                blocks: VecDeque::new(),
                len: 0,
            }),
        };
        cache.remember(0..BLOCK * 2, |_| unreachable!()).unwrap();
        let mut visited = Vec::new();
        cache
            .remember(BLOCK * 2..BLOCK * 3, |&n| {
                visited.push(n);
                n % 2 == 0
            })
            .unwrap();
        assert_eq!(visited, (0..BLOCK).collect::<Vec<_>>());
        let mut q = cache.queue.lock();
        assert_eq!(q.len, BLOCK * 3 - BLOCK / 2);
        let mut out = Vec::new();
        while q.len != 0 {
            let batch = q.take(usize::MAX);
            assert!(!batch.spilled());
            out.extend(batch);
        }
        assert_eq!(
            out,
            (BLOCK..BLOCK * 2)
                .chain((1..BLOCK).step_by(2))
                .chain(BLOCK * 2..BLOCK * 3)
                .collect::<Vec<_>>()
        );
    }
}
