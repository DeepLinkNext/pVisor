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

use super::wal_namespace::{CHUNK_BYTES, ROOT_WAL_MAX_BYTES, wire::MAX_FRAME};
use crate::{
    prelude::*,
    thread::work_queue::{self, WorkPriority},
    time::{clocks::MonotonicClock, wait::WaitTimeout},
};

const MAPPED_BYTES: usize = 1 << 20;
const BUFFER_BYTES: usize = 2 * MAPPED_BYTES;
pub(super) const TRANSFER: usize = 64 << 10;
const MAX_SEGMENTS: usize = 128;
// Leave room for metadata producers, which still append under the stage lock.
const MAX_RESERVED_WRITE: usize = 256 << 10;
const STALL_TIMEOUT: Duration = Duration::from_secs(30);
const _: () = {
    assert!(MAX_FRAME <= TRANSFER);
    let frames = MAX_RESERVED_WRITE.div_ceil(CHUNK_BYTES);
    assert!((frames + 1) * MAX_FRAME <= BUFFER_BYTES && frames < MAX_SEGMENTS);
};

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
    reserved: QueueSpace,
    running: bool,
    // A submit racing an in-flight failure requests another attempt.
    submissions: usize,
    transfer_error: Option<Error>,
    publish_error: Option<Error>,
}

#[derive(Clone, Copy, Default)]
struct QueueSpace {
    bytes: usize,
    segments: usize,
}

impl QueueSpace {
    fn for_write(bytes: usize) -> Option<Self> {
        if bytes == 0 || bytes > MAX_RESERVED_WRITE {
            return None;
        }
        let frames = bytes.div_ceil(CHUNK_BYTES);
        Some(Self {
            bytes: bytes + frames * (MAX_FRAME - CHUNK_BYTES),
            segments: frames,
        })
    }
}

enum Action {
    Transfer { offset: usize, bytes: Arc<Vec<u8>> },
    Publish { previous: usize, end: usize },
}

impl Stream {
    fn has_space(&self, space: QueueSpace) -> bool {
        let segments = self.pending.len() + usize::from(!self.tail.is_empty());
        self.end - self.released + self.reserved.bytes + space.bytes <= BUFFER_BYTES
            && segments + self.reserved.segments + space.segments <= MAX_SEGMENTS
    }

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
    write_reservation: Mutex<()>,
    progress: WaitQueue,
    stalled: AtomicBool,
}

impl Journal {
    pub(super) fn new(session: Arc<FuseSession>) -> Self {
        Self {
            session,
            stream: Mutex::new(Stream::default()),
            write_reservation: Mutex::new(()),
            progress: WaitQueue::new(),
            stalled: AtomicBool::new(false),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.stream.lock().end
    }

    /// Reserves transient queue space for one bounded write before locking the stage.
    /// The reservation does not stage bytes or move the checkpoint cursor.
    pub(super) fn reserve_write(
        self: &Arc<Self>,
        bytes: usize,
    ) -> Result<Option<WriteReservation<'_>>> {
        let Some(space) = QueueSpace::for_write(bytes) else {
            return Ok(None);
        };
        let exclusive = self.write_reservation.lock();
        let mut s = self.wait_for(|| {
            let s = self.stream.lock();
            if s.end == ROOT_WAL_MAX_BYTES {
                Some(Err(Errno::ENOSPC.into()))
            } else if s.has_space(space) {
                Some(Ok(s))
            } else {
                s.transfer_error.map(Err)
            }
        })?;
        s.reserved = space;
        Ok(Some(WriteReservation {
            journal: self,
            _exclusive: exclusive,
        }))
    }

    pub(super) fn append(self: &Arc<Self>, frame: &[u8]) -> Result<()> {
        // Bound both payload and metadata for a producer issuing many tiny syncs.
        let ready = || {
            let s = self.stream.lock();
            if frame.len() > ROOT_WAL_MAX_BYTES - s.end {
                Some(Err(Errno::ENOSPC.into()))
            } else if s.has_space(QueueSpace {
                bytes: frame.len(),
                segments: 1,
            }) {
                Some(Ok(s))
            } else {
                s.transfer_error.map(Err)
            }
        };
        let mut s = self.wait_for(ready)?;
        self.append_locked(&mut s, frame)
    }

    fn append_locked(self: &Arc<Self>, s: &mut Stream, frame: &[u8]) -> Result<()> {
        if self.stalled.load(Ordering::Acquire) {
            return_errno!(Errno::ETIMEDOUT);
        }
        if frame.len() > ROOT_WAL_MAX_BYTES - s.end {
            return_errno!(Errno::ENOSPC);
        }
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
            self.start(s);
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
            // A queued caller owns no DMA. Only wal_io can declare the transport stalled.
            Err(_) => Err(Errno::ETIMEDOUT.into()),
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
        // Only released bytes are immutable in the shared window.
        let mapped = MAPPED_BYTES.saturating_sub(offset).min(stored);
        if mapped != 0 {
            #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
            crate::device::read_wal_bytes(offset, &mut dst[..mapped])?;
            #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
            return_errno!(Errno::EOPNOTSUPP);
        }
        if stored == mapped {
            return Ok(());
        }
        let mut pos = offset + mapped;
        self.wal_io(|wait| {
            for chunk in dst[mapped..stored].chunks_mut(TRANSFER) {
                self.session.wal_read(pos as u64, chunk, wait)?;
                pos += chunk.len();
            }
            Ok(())
        })
    }
}

pub(super) struct WriteReservation<'a> {
    journal: &'a Arc<Journal>,
    _exclusive: MutexGuard<'a, ()>,
}

impl WriteReservation<'_> {
    pub(super) fn append(&mut self, frame: &[u8]) -> Result<()> {
        let mut s = self.journal.stream.lock();
        debug_assert!(s.reserved.segments > 0 && frame.len() <= s.reserved.bytes);
        self.journal.append_locked(&mut s, frame)?;
        s.reserved.bytes -= frame.len();
        s.reserved.segments -= 1;
        Ok(())
    }
}

impl Drop for WriteReservation<'_> {
    fn drop(&mut self) {
        let unused = core::mem::take(&mut self.journal.stream.lock().reserved);
        if unused.bytes != 0 || unused.segments != 0 {
            self.journal.progress.wake_all();
        }
    }
}

#[cfg(ktest)]
mod reservation_tests {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn credit_covers_the_largest_frame_for_each_write_chunk() {
        assert!(QueueSpace::for_write(0).is_none());
        for bytes in [1, CHUNK_BYTES, CHUNK_BYTES + 1, MAX_RESERVED_WRITE] {
            let credit = QueueSpace::for_write(bytes).unwrap();
            let frames = bytes.div_ceil(CHUNK_BYTES);
            assert_eq!(credit.segments, frames);
            assert_eq!(credit.bytes - bytes, frames * (MAX_FRAME - CHUNK_BYTES));
        }
        assert!(QueueSpace::for_write(MAX_RESERVED_WRITE + 1).is_none());
    }

    #[ktest]
    fn sealing_a_tail_cannot_consume_reserved_space() {
        let mut s = Stream {
            end: MAPPED_BYTES,
            tail: vec![0; TRANSFER],
            reserved: QueueSpace::for_write(MAX_RESERVED_WRITE).unwrap(),
            ..Default::default()
        };
        let fits = QueueSpace {
            bytes: BUFFER_BYTES - s.end - s.reserved.bytes,
            segments: MAX_SEGMENTS - s.reserved.segments - 1,
        };
        let too_many = QueueSpace {
            segments: fits.segments + 1,
            ..fits
        };
        for seal in [false, true] {
            if seal {
                s.seal(true);
            }
            assert!(s.has_space(fits));
            assert!(!s.has_space(too_many));
            assert_eq!(s.end, MAPPED_BYTES);
        }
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
        // An append can share only its first page with the preceding extent.
        let last_end = self.ranges.last_key_value().map_or(0, |(_, &(end, _))| end);
        if range.start >= last_end {
            let first_new = (range.start / PAGE_SIZE).max(last_end.div_ceil(PAGE_SIZE));
            self.pages += range.end.div_ceil(PAGE_SIZE) - first_new;
            self.ranges.insert(range.start, (range.end, source));
            return;
        }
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
    ) -> impl Iterator<Item = (Range<usize>, usize)> + Clone + '_ {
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
