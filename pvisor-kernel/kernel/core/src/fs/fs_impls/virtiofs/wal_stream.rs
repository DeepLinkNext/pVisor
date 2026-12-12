// SPDX-License-Identifier: MPL-2.0

//! The published cursor and the staged end are independent. File extents
//! refer to immutable payload bytes on either side of the in-memory tail.

use alloc::collections::{BTreeMap, VecDeque};
use core::{
    ops::Range,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use ostd::sync::WaitQueue;

use aster_fuse::FuseError;
use aster_virtio::device::filesystem::device::{FuseSession, WalWait};

use crate::{
    prelude::*,
    thread::work_queue::{self, WorkPriority},
    time::{clocks::MonotonicClock, wait::WaitTimeout},
};

const MAPPED_BYTES: usize = 1 << 20;
const BUFFER_BYTES: usize = 2 * MAPPED_BYTES;
const TRANSFER: usize = 64 << 10;
const STALL_TIMEOUT: Duration = Duration::from_secs(30);
const _: () = assert!(super::wal_namespace::wire::MAX_FRAME <= TRANSFER);

fn reserve_transfer(bytes: &mut Vec<u8>, additional: usize) -> Result<()> {
    let len = bytes.len() + additional;
    if len > bytes.capacity() {
        bytes
            .try_reserve_exact(len.next_power_of_two() - bytes.len())
            .map_err(|_| Error::new(Errno::ENOMEM))?;
    }
    Ok(())
}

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
    checkpoint: usize,
    acknowledged: usize,
    pending: VecDeque<Segment>,
    tail: Vec<u8>,
    running: bool,
    // A submit racing an in-flight failure requests another attempt.
    submissions: usize,
    transfer_error: Option<Error>,
    publish_error: Option<Error>,
}

enum Action {
    Transfer { offset: usize, bytes: Arc<Vec<u8>> },
    Publish { previous: usize, end: usize },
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

    fn next(&self) -> Option<Action> {
        if self.checkpoint > self.acknowledged && self.publish_error.is_none() {
            Some(Action::Publish {
                previous: self.published,
                end: self.checkpoint,
            })
        } else if self.transfer_error.is_none() {
            self.pending.front().map(|segment| Action::Transfer {
                offset: self.released,
                bytes: segment.bytes.clone(),
            })
        } else {
            None
        }
    }
}

pub(super) struct Journal {
    session: Arc<FuseSession>,
    stream: Mutex<Stream>,
    progress: WaitQueue,
    stalled: AtomicBool,
}

impl Journal {
    pub(super) fn new(session: Arc<FuseSession>) -> Self {
        Self {
            session,
            stream: Mutex::new(Stream::default()),
            progress: WaitQueue::new(),
            stalled: AtomicBool::new(false),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.stream.lock().end
    }

    pub(super) fn append(self: &Arc<Self>, frame: &[u8]) -> Result<()> {
        // Bound both payload and metadata for a producer issuing many tiny syncs.
        let ready = || {
            let s = self.stream.lock();
            if frame.len() > super::wal_namespace::ROOT_WAL_MAX_BYTES - s.end {
                Some(Err(Errno::ENOSPC.into()))
            } else if s.end - s.released + frame.len() <= BUFFER_BYTES && s.pending.len() < 128 {
                Some(Ok(s))
            } else {
                s.transfer_error.map(Err)
            }
        };
        let mut s = self.wait_for(ready)?;
        let end = s.end + frame.len();

        // Bound contiguous allocations to one transfer. A frame can span
        // transfers, but reserve both pieces before changing the stream.
        let (prefix, suffix) = frame.split_at(frame.len().min(TRANSFER - s.tail.len()));
        let mut next = Vec::new();
        reserve_transfer(&mut next, suffix.len())?;
        reserve_transfer(&mut s.tail, prefix.len())?;
        s.tail.extend_from_slice(prefix);
        if !suffix.is_empty() {
            next.extend_from_slice(suffix);
            s.seal(false);
            s.tail = next;
            self.start(&mut s);
        }
        s.end = end;
        Ok(())
    }

    pub(super) fn submit(self: &Arc<Self>) -> usize {
        let mut s = self.stream.lock();
        s.seal(true);
        s.submissions = s.submissions.wrapping_add(1);
        s.transfer_error = None;
        s.publish_error = None;
        self.start(&mut s);
        s.end
    }

    pub(super) fn wait(&self, end: usize) -> Result<()> {
        self.wait_for(|| {
            let s = self.stream.lock();
            if s.acknowledged >= end {
                Some(Ok(()))
            } else {
                s.publish_error.or(s.transfer_error).map(Err)
            }
        })
    }

    fn wait_for<T>(&self, mut ready: impl FnMut() -> Option<Result<T>>) -> Result<T> {
        let mut ready = || {
            if self.stalled.load(Ordering::Acquire) {
                Some(Err(Errno::ETIMEDOUT.into()))
            } else {
                ready()
            }
        };
        if let Some(result) = ready() {
            return result;
        }
        match self.progress.wait_until_or_timeout(ready, &STALL_TIMEOUT) {
            Ok(result) => result,
            Err(_) => {
                self.mark_stalled();
                Err(Errno::ETIMEDOUT.into())
            }
        }
    }

    fn mark_stalled(&self) {
        self.stalled.store(true, Ordering::Release);
        self.progress.wake_all();
    }

    fn wal_io<T>(
        &self,
        io: impl FnOnce(&WalWait<'_>) -> core::result::Result<T, FuseError>,
    ) -> Result<T> {
        if self.stalled.load(Ordering::Acquire) {
            return Err(Errno::ETIMEDOUT.into());
        }
        let monotonic = MonotonicClock::get();
        let deadline = monotonic.read_time() + STALL_TIMEOUT;
        let wait = |queue: &WaitQueue, ready: &mut dyn FnMut() -> bool| {
            let remaining = deadline.saturating_sub(monotonic.read_time());
            queue
                .wait_until_or_timeout(|| ready().then_some(()), &remaining)
                .is_ok()
        };
        match io(&wait) {
            Err(FuseError::TimedOut) => {
                self.mark_stalled();
                Err(Errno::ETIMEDOUT.into())
            }
            result => result.map_err(Error::from),
        }
    }

    fn start(self: &Arc<Self>, s: &mut Stream) {
        if s.running || self.stalled.load(Ordering::Acquire) || s.next().is_none() {
            return;
        }
        s.running = true;
        let journal = self.clone();
        work_queue::submit_work_func(move || journal.run(), WorkPriority::Normal);
    }

    fn run(&self) {
        loop {
            let (action, submission) = {
                let mut s = self.stream.lock();
                if self.stalled.load(Ordering::Acquire) {
                    s.running = false;
                    return;
                }
                let Some(action) = s.next() else {
                    s.running = false;
                    return;
                };
                (action, s.submissions)
            };
            match action {
                Action::Transfer { offset, bytes } => {
                    let result = self.transfer(offset, &bytes);
                    let mut s = self.stream.lock();
                    match result {
                        Ok(()) => {
                            let segment = s.pending.pop_front().unwrap();
                            s.released = offset + bytes.len();
                            if segment.commit {
                                s.checkpoint = s.released;
                            }
                        }
                        Err(err) if s.submissions == submission => s.transfer_error = Some(err),
                        Err(_) => {}
                    }
                    self.progress.wake_all();
                }
                Action::Publish { previous, end } => {
                    let result = self.publish(previous, end);
                    let mut s = self.stream.lock();
                    match result {
                        Ok(()) => s.acknowledged = end,
                        Err(err) if s.submissions == submission => s.publish_error = Some(err),
                        Err(_) => {}
                    }
                    // A failed exchange must not stop staging later segments.
                    self.progress.wake_all();
                }
            }
        }
    }

    fn publish(&self, previous: usize, end: usize) -> Result<()> {
        // A lost reply can retry the same cursor without restaging its bytes.
        if end > previous {
            #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
            crate::device::publish_wal_cursor(previous, end)?;
            #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
            return_errno!(Errno::EOPNOTSUPP);
            self.stream.lock().published = end;
        }
        self.wal_io(|wait| self.session.wal_sync(wait))
    }

    fn transfer(&self, offset: usize, bytes: &[u8]) -> Result<()> {
        let mapped = MAPPED_BYTES.saturating_sub(offset).min(bytes.len());
        if mapped != 0 {
            #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
            crate::device::stage_wal_bytes(offset, &bytes[..mapped])?;
            #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
            return_errno!(Errno::EOPNOTSUPP);
        }
        if mapped < bytes.len() {
            self.wal_io(|wait| {
                self.session
                    .wal_append((offset + mapped) as u64, &bytes[mapped..], wait)
            })?;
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
        if stored == 0 {
            return Ok(());
        }
        let mut pos = offset;
        self.wal_io(|wait| {
            for chunk in dst[..stored].chunks_mut(TRANSFER) {
                self.session.wal_read(pos as u64, chunk, wait)?;
                pos += chunk.len();
            }
            Ok(())
        })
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
