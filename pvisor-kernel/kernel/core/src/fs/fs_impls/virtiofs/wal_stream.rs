// SPDX-License-Identifier: MPL-2.0

//! The published cursor and the staged end are independent. File extents
//! refer to immutable payload bytes on either side of the in-memory tail.

use alloc::collections::BTreeMap;
use core::ops::Range;

use aster_virtio::device::filesystem::device::FuseSession;

use crate::prelude::*;

const WINDOW: usize = 1 << 20;
const TRANSFER: usize = 64 << 10;

pub(super) struct Journal {
    session: Arc<FuseSession>,
    base: usize,
    published: usize,
    root_stage: bool,
    tail: Vec<u8>,
}

impl Journal {
    pub(super) fn new(session: Arc<FuseSession>) -> Self {
        Self {
            session,
            base: 0,
            published: 0,
            root_stage: ostd::boot::boot_info()
                .kernel_cmdline
                .split_ascii_whitespace()
                .take_while(|a| *a != "--")
                .any(|a| a == "PVISOR_ROOT_WAL=1"),
            tail: Vec::new(),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.base + self.tail.len()
    }

    pub(super) fn append(&mut self, frame: &[u8]) -> Result<()> {
        if self
            .len()
            .checked_add(frame.len())
            .is_none_or(|n| n > i64::MAX as usize - PAGE_SIZE)
        {
            return_errno!(Errno::EFBIG);
        }
        if self.tail.len() + frame.len() > WINDOW {
            self.flush()?;
        }
        self.tail
            .try_reserve(frame.len())
            .map_err(|_| Error::new(Errno::ENOMEM))?;
        self.tail.extend_from_slice(frame);
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        let mut pos = self.base;
        if pos < WINDOW {
            let len = self.tail.len().min(WINDOW - pos);
            if len != 0 {
                #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
                crate::device::stage_wal_bytes(pos, &self.tail[..len])?;
                #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
                return_errno!(Errno::EOPNOTSUPP);
                pos += len;
            }
        }
        for chunk in self.tail[pos - self.base..].chunks(TRANSFER) {
            self.session.wal_append(pos as u64, chunk)?;
            pos += chunk.len();
        }
        self.base = pos;
        self.tail.clear();
        Ok(())
    }

    pub(super) fn checkpoint(&mut self) -> Result<()> {
        self.flush()?;
        if self.base != self.published {
            #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
            crate::device::publish_wal_cursor(self.published, self.base)?;
            #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
            return_errno!(Errno::EOPNOTSUPP);
            self.published = self.base;
        }
        Ok(())
    }

    pub(super) fn materialize_root(&self) -> Result<()> {
        if self.root_stage {
            self.session.syncfs()?;
        }
        Ok(())
    }

    pub(super) fn read(&self, offset: usize, dst: &mut [u8]) -> Result<()> {
        if offset
            .checked_add(dst.len())
            .is_none_or(|end| end > self.len())
        {
            return_errno!(Errno::EIO);
        }
        let staged = self.base.saturating_sub(offset).min(dst.len());
        let (stored, pending) = dst.split_at_mut(staged);
        let mut pos = offset;
        for chunk in stored.chunks_mut(TRANSFER) {
            self.session.wal_read(pos as u64, chunk)?;
            pos += chunk.len();
        }
        if !pending.is_empty() {
            let start = pos - self.base;
            pending.copy_from_slice(&self.tail[start..start + pending.len()]);
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Extents {
    ranges: BTreeMap<usize, (usize, usize)>,
    pages: usize,
}

impl Extents {
    pub(super) fn allocated_pages(&self) -> usize {
        self.pages
    }

    fn split(&mut self, at: usize) {
        if let Some((&start, (end, source))) = self.ranges.range_mut(..at).next_back()
            && *end > at
        {
            let right = (*end, *source + (at - start));
            *end = at;
            self.ranges.insert(at, right);
        }
    }

    pub(super) fn replace(&mut self, range: Range<usize>, source: usize) {
        self.pages += (range.start / PAGE_SIZE..range.end.div_ceil(PAGE_SIZE))
            .filter(|idx| !self.overlaps(idx * PAGE_SIZE..(idx + 1) * PAGE_SIZE))
            .count();
        self.split(range.start);
        self.split(range.end);
        while let Some((&key, _)) = self.ranges.range(range.clone()).next() {
            self.ranges.remove(&key);
        }
        self.ranges.insert(range.start, (range.end, source));
    }

    pub(super) fn truncate(&mut self, at: usize) {
        self.split(at);
        let removed = self.ranges.split_off(&at);
        let mut last = self
            .ranges
            .last_key_value()
            .map_or(0, |(_, &(end, _))| end.div_ceil(PAGE_SIZE));
        for (start, (end, _)) in removed {
            let next = end.div_ceil(PAGE_SIZE);
            self.pages -= next.saturating_sub(last.max(start / PAGE_SIZE));
            last = next;
        }
    }

    pub(super) fn overlaps(&self, range: Range<usize>) -> bool {
        self.ranges
            .range(..range.end)
            .next_back()
            .is_some_and(|(_, (end, _))| *end > range.start)
    }

    pub(super) fn parts(
        &self,
        range: Range<usize>,
    ) -> impl Iterator<Item = (Range<usize>, usize)> + '_ {
        let first = self
            .ranges
            .range(..range.start)
            .next_back()
            .filter(|(_, (end, _))| *end > range.start)
            .map_or(range.start, |(&start, _)| start);
        self.ranges
            .range(first..range.end)
            .map(move |(&start, &(end, source))| {
                let from = start.max(range.start);
                (from..end.min(range.end), source + (from - start))
            })
    }
}
