// SPDX-License-Identifier: MPL-2.0

//! The published cursor and the staged end are independent. File extents
//! refer to immutable payload bytes on either side of the in-memory tail.

use alloc::collections::{BTreeMap, VecDeque};
use core::ops::Range;
use ostd::sync::WaitQueue;

use aster_virtio::device::filesystem::device::FuseSession;

use crate::{
    prelude::*,
    thread::work_queue::{self, WorkPriority},
};

const WINDOW: usize = 1 << 20;
const TRANSFER: usize = 64 << 10;

// Each sealed prefix stays readable in the guest until the worker accepts it.
struct Segment {
    bytes: Arc<Vec<u8>>,
    commit: bool,
}

#[derive(Default)]
struct Stream {
    end: usize,
    released: usize,
    published: usize,
    acknowledged: usize,
    pending: VecDeque<Segment>,
    tail: Vec<u8>,
    running: bool,
    error: Option<Error>,
}

impl Stream {
    fn seal(&mut self, commit: bool) {
        if !self.tail.is_empty() {
            self.pending.push_back(Segment {
                bytes: Arc::new(core::mem::take(&mut self.tail)),
                commit,
            });
        }
    }
}

pub(super) struct Journal {
    session: Arc<FuseSession>,
    stream: Mutex<Stream>,
    progress: WaitQueue,
}

impl Journal {
    pub(super) fn new(session: Arc<FuseSession>) -> Self {
        Self {
            session,
            stream: Mutex::new(Stream::default()),
            progress: WaitQueue::new(),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.stream.lock().end
    }

    pub(super) fn append(self: &Arc<Self>, frame: &[u8]) -> Result<()> {
        // Bound both payload and metadata for a producer issuing many tiny syncs.
        let mut s = self.progress.wait_until(|| {
            let s = self.stream.lock();
            if s.end - s.released + frame.len() <= 2 * WINDOW && s.pending.len() < 128 {
                Some(Ok(s))
            } else {
                s.error.map(Err)
            }
        })?;
        let end = s
            .end
            .checked_add(frame.len())
            .filter(|&n| n <= i64::MAX as usize - PAGE_SIZE)
            .ok_or(Errno::EFBIG)?;
        if s.tail.len() + frame.len() > WINDOW {
            let mut next = Vec::new();
            next.try_reserve(frame.len())
                .map_err(|_| Error::new(Errno::ENOMEM))?;
            s.seal(false);
            s.tail = next;
            self.start(&mut s);
        } else {
            s.tail
                .try_reserve(frame.len())
                .map_err(|_| Error::new(Errno::ENOMEM))?;
        }
        s.tail.extend_from_slice(frame);
        s.end = end;
        Ok(())
    }

    pub(super) fn submit(self: &Arc<Self>) -> usize {
        let mut s = self.stream.lock();
        s.seal(true);
        s.error = None;
        self.start(&mut s);
        s.end
    }

    pub(super) fn wait(&self, end: usize) -> Result<()> {
        self.progress.wait_until(|| {
            let s = self.stream.lock();
            if s.acknowledged >= end {
                Some(Ok(()))
            } else {
                s.error.map(Err)
            }
        })
    }

    fn start(self: &Arc<Self>, s: &mut Stream) {
        if s.running || s.pending.is_empty() || s.error.is_some() {
            return;
        }
        s.running = true;
        let journal = self.clone();
        work_queue::submit_work_func(move || journal.run(), WorkPriority::Normal);
    }

    fn run(&self) {
        loop {
            let (offset, bytes, commit, published) = {
                let mut s = self.stream.lock();
                let Some(segment) = s.pending.front() else {
                    s.running = false;
                    return;
                };
                (
                    s.released,
                    segment.bytes.clone(),
                    segment.commit,
                    s.published,
                )
            };
            let end = offset + bytes.len();
            let result = (|| -> Result<()> {
                // A lost or failed commit reply retries the already published cursor.
                if end > published {
                    self.transfer(offset, &bytes)?;
                    if commit {
                        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
                        crate::device::publish_wal_cursor(published, end)?;
                        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
                        return_errno!(Errno::EOPNOTSUPP);
                        self.stream.lock().published = end;
                    }
                }
                if commit {
                    self.session.syncfs()?;
                }
                Ok(())
            })();
            let mut s = self.stream.lock();
            if let Err(err) = result {
                s.error = Some(err);
                s.running = false;
                self.progress.wake_all();
                return;
            }
            s.pending.pop_front();
            s.released = end;
            if commit {
                s.acknowledged = end;
            }
            self.progress.wake_all();
        }
    }

    fn transfer(&self, offset: usize, bytes: &[u8]) -> Result<()> {
        let mapped = WINDOW.saturating_sub(offset).min(bytes.len());
        if mapped != 0 {
            #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
            crate::device::stage_wal_bytes(offset, &bytes[..mapped])?;
            #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
            return_errno!(Errno::EOPNOTSUPP);
        }
        let mut pos = offset + mapped;
        for chunk in bytes[mapped..].chunks(TRANSFER) {
            self.session.wal_append(pos as u64, chunk)?;
            pos += chunk.len();
        }
        Ok(())
    }

    pub(super) fn read(&self, offset: usize, dst: &mut [u8]) -> Result<()> {
        let s = self.stream.lock();
        let end = offset
            .checked_add(dst.len())
            .filter(|&end| end <= s.end)
            .ok_or(Errno::EIO)?;
        let stored = s.released.saturating_sub(offset).min(dst.len());
        if stored < dst.len() {
            let mut base = s.released;
            for bytes in s
                .pending
                .iter()
                .map(|seg| seg.bytes.as_slice())
                .chain(core::iter::once(s.tail.as_slice()))
            {
                let from = offset.max(base);
                let to = end.min(base + bytes.len());
                if from < to {
                    dst[from - offset..to - offset].copy_from_slice(&bytes[from - base..to - base]);
                }
                base += bytes.len();
                if base >= end {
                    break;
                }
            }
        }
        drop(s);
        let mut pos = offset;
        for chunk in dst[..stored].chunks_mut(TRANSFER) {
            self.session.wal_read(pos as u64, chunk)?;
            pos += chunk.len();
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
