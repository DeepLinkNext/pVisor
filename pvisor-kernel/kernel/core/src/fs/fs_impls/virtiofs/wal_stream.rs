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
use aster_virtio::device::filesystem::device::{FuseSession, WalAppend, WalSync, WalWait};

use super::wal_namespace::handoff;
use super::wal_namespace::{
    CHUNK_BYTES, ROOT_WAL_MAX_BYTES, WAL_BLOCK, WAL_RELEASE, wire::MAX_FRAME,
};
use crate::{
    prelude::*,
    thread::work_queue::{self, WorkPriority},
    time::clocks::MonotonicClock,
};

const MAPPED_BYTES: usize = 1 << 20;
const BUFFER_BYTES: usize = 2 * MAPPED_BYTES;
pub(super) const TRANSFER: usize = 64 << 10;
const MAX_SEGMENTS: usize = 128;
const RECLAIM_INTERVAL: usize = ROOT_WAL_MAX_BYTES / 4;
const RELEASE_BATCH: usize = 256;
// Leave room for metadata producers, which still append under the stage lock.
pub(super) const MAX_RESERVED_WRITE: usize = 256 << 10;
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

#[derive(Default)]
struct Stream {
    end: usize,
    released: usize,
    published: usize,
    acknowledged: usize,
    scanned: usize,
    blocks: BTreeMap<usize, Arc<()>>,
    handoff: Option<handoff::Tracker>,
    pressure: Option<usize>,
    // Keep the in-flight segment charged and readable until transfer completes.
    pending: VecDeque<Arc<Vec<u8>>>,
    tail: Vec<u8>,
    // Retain at most one write burst of completed transfers.
    spare: [Vec<u8>; MAX_RESERVED_WRITE / TRANSFER],
    last_frame_len: usize,
    spare_payload: Vec<u8>,
    reserved: QueueSpace,
    transferring: bool,
    publishing: bool,
    // A caller may time out or be killed while the host still owns the barrier.
    pending_sync: Option<WalSync>,
    // Bound to the immutable front segment until its exact reply arrives.
    pending_append: Option<WalAppend>,
    // Do not queue another reclaim hint while an earlier one is unresolved.
    pending_release: Option<WalAppend>,
    // A submit racing an in-flight failure requests another attempt.
    submissions: usize,
    transfer_error: Option<Error>,
}

#[derive(Clone, Copy, Default)]
struct QueueSpace {
    bytes: usize,
    segments: usize,
}

#[derive(Clone, Copy)]
enum QueueRequest {
    Reserve(QueueSpace),
    Append,
    UseReservation,
}

impl QueueSpace {
    fn release(&mut self, credit: Self) {
        self.bytes -= credit.bytes;
        self.segments -= credit.segments;
    }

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

// Splitting an extent retains both pins until both fragments disappear.
#[derive(Clone)]
pub(super) struct Payload {
    offset: usize,
    live: Option<Arc<()>>,
    _first: Arc<()>,
    _last: Option<Arc<()>>,
}

impl Stream {
    fn reserve(&mut self, space: QueueSpace) -> bool {
        // Even with every writer paused before commit, metadata must fit
        // beside an unsealed tail without waiting for a writer's stage lock.
        if self.reserved.bytes + space.bytes > BUFFER_BYTES - TRANSFER - MAX_FRAME
            || self.reserved.segments + space.segments > MAX_SEGMENTS - 2
            || !self.has_space(space)
        {
            return false;
        }
        self.reserved.bytes += space.bytes;
        self.reserved.segments += space.segments;
        true
    }

    fn fits(&self, bytes: usize) -> bool {
        self.end.checked_add(bytes).is_some_and(|next| {
            next <= i64::MAX as usize - TRANSFER && next - self.acknowledged <= ROOT_WAL_MAX_BYTES
        })
    }

    // A producer may catch up with an already submitted checkpoint. Waiting
    // here never creates a new barrier or grants space before it succeeds.
    fn admission(&self, bytes: usize) -> Option<Result<()>> {
        if self.fits(bytes) {
            Some(Ok(()))
        } else if self.publishing {
            None
        } else if self.pressure.is_some() {
            self.transfer_error.map(Err)
        } else {
            Some(Err(Errno::ENOSPC.into()))
        }
    }

    // A sealed tail ends at a complete frame. The transfer worker will
    // submit the checkpoint only after it has staged the whole prefix.
    fn request_checkpoint(&mut self) -> bool {
        if self.end - self.acknowledged < ROOT_WAL_MAX_BYTES / 2
            || self.publishing
            || self.pressure.is_some()
            || self.transfer_error.is_some()
            || self.tail.is_empty()
        {
            return false;
        }
        self.seal();
        self.pressure = Some(self.end);
        true
    }

    fn pin(&mut self, offset: usize, len: usize) -> Payload {
        debug_assert!(len != 0 && len <= WAL_BLOCK);
        let first = offset / WAL_BLOCK;
        let last = (offset + len - 1) / WAL_BLOCK;
        Payload {
            offset,
            live: None,
            _first: self.blocks.entry(first).or_default().clone(),
            _last: (first != last).then(|| self.blocks.entry(last).or_default().clone()),
        }
    }

    fn pin_write(&mut self, start: usize, len: usize, object: Option<u64>, file: u64) -> Payload {
        let mut payload = self.pin(start, len);
        if let Some(tracker) = &mut self.handoff {
            payload.live = Some(tracker.track(start, len, object, file));
        }
        payload
    }

    fn track_complete_blocks(&mut self, end: usize) {
        // Metadata-only blocks have no file extent to register them.
        for id in self.scanned.max(MAPPED_BYTES) / WAL_BLOCK..end / WAL_BLOCK {
            self.blocks.entry(id).or_default();
        }
        self.scanned = end;
    }

    fn dead_blocks(&self, first: usize) -> impl Iterator<Item = usize> + '_ {
        self.blocks
            .range(first..self.scanned / WAL_BLOCK)
            .filter_map(|(&id, pin)| (Arc::strong_count(pin) == 1).then_some(id))
    }

    fn has_space(&self, space: QueueSpace) -> bool {
        let segments = self.pending.len() + usize::from(!self.tail.is_empty());
        let reserved = self.reserved;
        self.end - self.released + reserved.bytes + space.bytes <= BUFFER_BYTES
            && segments + reserved.segments + space.segments <= MAX_SEGMENTS
    }

    fn recycle(&mut self, bytes: Arc<Vec<u8>>) {
        if bytes.capacity() == TRANSFER
            && let Some(slot) = self.spare.iter_mut().find(|v| v.capacity() == 0)
            && let Ok(mut buf) = Arc::try_unwrap(bytes)
        {
            buf.clear();
            *slot = buf;
        }
    }

    // Reserve before changing the accepted prefix. Even if a 64 KiB
    // transfer cannot grow, the next frame can fit in a fresh segment.
    fn buffer_frame(
        &mut self,
        frame: &[u8],
        reserve: impl Fn(&mut Vec<u8>, usize) -> Result<()>,
    ) -> Result<bool> {
        let split = frame.len().min(TRANSFER - self.tail.len());
        let (prefix, suffix) = frame.split_at(split);
        let mut prepare = |buf: &mut Vec<u8>, additional: usize| {
            let len = buf.len() + additional;
            if len > buf.capacity()
                && len >= CHUNK_BYTES
                && let Some(slot) = self.spare.iter_mut().find(|v| v.capacity() >= len)
            {
                slot.extend_from_slice(buf);
                *buf = core::mem::take(slot);
                return Ok(());
            }
            reserve(buf, additional)
        };
        let mut next = Vec::new();
        prepare(&mut next, suffix.len())?;
        if let Err(err) = prepare(&mut self.tail, prefix.len()) {
            if self.tail.is_empty() {
                return Err(err);
            }
            prepare(&mut next, frame.len())?;
            next.extend_from_slice(frame);
        } else {
            self.tail.extend_from_slice(prefix);
            if suffix.is_empty() {
                return Ok(false);
            }
            next.extend_from_slice(suffix);
        }
        self.seal();
        self.tail = next;
        Ok(true)
    }

    fn seal(&mut self) {
        if !self.tail.is_empty() {
            self.pending
                .push_back(Arc::new(core::mem::take(&mut self.tail)));
        }
        self.last_frame_len = 0;
    }

    fn replace_last(&mut self, object: u64, offset: u64, data: &[u8]) -> Option<usize> {
        let start = self.tail.len().checked_sub(self.last_frame_len)?;
        super::wal_namespace::wire::replace_write(&mut self.tail[start..], object, offset, data)
            .then_some(self.end - self.last_frame_len)
    }

    // Claim only the tail sealed by this sync. A worker already staging
    // earlier data keeps exclusive ownership of the queue.
    fn seal_for_sync(&mut self) -> bool {
        let inline = !self.transferring && self.pending.is_empty() && !self.tail.is_empty();
        self.seal();
        if inline {
            self.transferring = true;
        }
        inline
    }

    fn publication_ready(&self, end: usize) -> Option<Result<()>> {
        if end <= self.acknowledged {
            Some(Ok(()))
        } else if end > self.released {
            // A later transfer failure cannot invalidate a staged prefix.
            self.transfer_error.map(Err)
        } else {
            (!self.publishing).then_some(Ok(()))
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
            stream: Mutex::new(Stream {
                handoff: ostd::boot::boot_info()
                    .kernel_cmdline
                    .split_ascii_whitespace()
                    .take_while(|arg| *arg != "--")
                    .any(|arg| arg == "pvisor_wal_handoff=1")
                    .then(handoff::Tracker::default),
                ..Stream::default()
            }),
            progress: WaitQueue::new(),
            stalled: AtomicBool::new(false),
        }
    }

    // The stage serializes producers. Pin before append so a checkpoint
    // racing cache installation cannot discard this payload.
    pub(super) fn pin(
        &self,
        relative: usize,
        len: usize,
        object: Option<u64>,
        file: u64,
    ) -> Payload {
        let mut s = self.stream.lock();
        let offset = s.end + relative;
        s.pin_write(offset, len, object, file)
    }

    pub(super) fn replace_extent(&self, edits: &mut Extents, range: Range<usize>, source: Payload) {
        edits.replace(range, source, &self.stream);
    }

    pub(super) fn truncate_extents(&self, edits: &mut Extents, at: usize) {
        edits.truncate(at, &self.stream);
    }

    /// Reserves transient queue space for one bounded write before locking the stage.
    /// The reservation does not stage bytes or move the checkpoint cursor.
    pub(super) fn reserve_write(self: &Arc<Self>, bytes: usize) -> Result<WriteReservation<'_>> {
        let space = QueueSpace::for_write(bytes).ok_or(Errno::EINVAL)?;
        let mut s = self.acquire_frame(space.bytes, QueueRequest::Reserve(space))?;
        Ok(WriteReservation {
            journal: self,
            remaining: space,
            payload: core::mem::take(&mut s.spare_payload),
        })
    }

    pub(super) fn append(self: &Arc<Self>, frame: &[u8]) -> Result<()> {
        let mut s = self.acquire_frame(frame.len(), QueueRequest::Append)?;
        self.append_locked(&mut s, frame)
    }

    // All appends hold the stage lock. A reservation covers transient queue
    // space only, so both paths must check the actual frame against the WAL.
    fn acquire_frame(
        self: &Arc<Self>,
        bytes: usize,
        request: QueueRequest,
    ) -> Result<MutexGuard<'_, Stream>> {
        let ready = || {
            let mut s = self.stream.lock();
            if let Err(err) = s.admission(bytes)? {
                if s.transfer_error.is_some() || err.error() != Errno::ENOSPC {
                    return Some(Err(s.transfer_error.unwrap_or(err)));
                }
                return Some(Ok(None));
            }
            let admitted = match request {
                QueueRequest::Reserve(space) => s.reserve(space),
                QueueRequest::Append => s.has_space(QueueSpace { bytes, segments: 1 }),
                QueueRequest::UseReservation => s.has_space(QueueSpace::default()),
            };
            if admitted {
                Some(Ok(Some(s)))
            } else {
                s.transfer_error.map(Err)
            }
        };
        if let Some(s) = self.wait_for(ready)? {
            return Ok(s);
        }
        // A concurrent barrier may have covered only a short prefix.
        // Retry once, without the stream lock, and charge only on success.
        self.sync()?;
        self.wait_for(ready)?
            .ok_or_else(|| Error::new(Errno::ENOSPC))
    }

    fn append_locked(self: &Arc<Self>, s: &mut Stream, frame: &[u8]) -> Result<()> {
        if self.stalled.load(Ordering::Acquire) {
            return_errno!(Errno::ETIMEDOUT);
        }
        if !s.fits(frame.len()) {
            return_errno!(Errno::ENOSPC);
        }
        let end = s.end + frame.len();

        if s.buffer_frame(frame, reserve_transfer)? {
            self.start(s);
        }
        s.end = end;
        s.last_frame_len = frame.len();
        if s.request_checkpoint() {
            self.start(s);
        }
        Ok(())
    }

    pub(super) fn sync(self: &Arc<Self>) -> Result<()> {
        let _sample = super::super::copy_stats::SYNC.start();
        let mut s = self.stream.lock();
        let end = s.end;
        let inline = s.seal_for_sync();
        s.submissions = s.submissions.wrapping_add(1);
        s.transfer_error = None;
        if !inline {
            self.start(&mut s);
        }
        drop(s);
        if inline {
            self.run(Some(end));
        }

        // The caller owns the barrier, leaving the work queue free to stage
        // later segments even on a single vCPU. Only one cursor may be in flight.
        let mut s = self.wait_for(|| {
            let s = self.stream.lock();
            s.publication_ready(end).map(|result| result.map(|()| s))
        })?;
        if end <= s.acknowledged {
            return Ok(());
        }
        s.publishing = true;
        let previous = s.published;
        // A failed barrier may have left a newer cursor visible. Never rewind it.
        let target = end.max(previous);
        drop(s);
        self.finish_publication(previous, target)
    }

    fn finish_publication(&self, previous: usize, target: usize) -> Result<()> {
        let result = self.publish(previous, target);
        if result.is_ok() {
            self.handoff(target);
            self.release_dead(target);
        }
        let mut s = self.stream.lock();
        if result.is_ok() {
            s.acknowledged = target;
        }
        s.publishing = false;
        drop(s);
        self.progress.wake_all();
        result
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
        match self.progress.pause_killable(ready, STALL_TIMEOUT) {
            Ok(result) => result,
            Err(error) if error.error() == Errno::ETIME => Err(Errno::ETIMEDOUT.into()),
            Err(error) => Err(error),
        }
    }

    fn mark_stalled(&self) {
        self.stalled.store(true, Ordering::Release);
        self.progress.wake_all();
    }

    fn bounded_io<T>(io: impl FnOnce(&WalWait<'_>) -> Result<T>) -> Result<T> {
        let clock = MonotonicClock::get();
        let deadline = clock.read_time() + STALL_TIMEOUT;
        let interrupted = core::cell::Cell::new(false);
        let wait = |queue: &WaitQueue, ready: &mut dyn FnMut() -> bool| {
            let remaining = deadline.saturating_sub(clock.read_time());
            if remaining.is_zero() {
                return ready();
            }
            match queue.pause_killable(|| ready().then_some(()), remaining) {
                Ok(()) => true,
                Err(error) => {
                    interrupted.set(error.error() == Errno::EINTR);
                    false
                }
            }
        };
        match io(&wait) {
            Err(error) if interrupted.get() && error.error() == Errno::ETIMEDOUT => {
                Err(Errno::EINTR.into())
            }
            result => result,
        }
    }

    fn start(self: &Arc<Self>, s: &mut Stream) {
        if s.transferring
            || self.stalled.load(Ordering::Acquire)
            || s.pending.is_empty()
            || s.transfer_error.is_some()
        {
            return;
        }
        s.transferring = true;
        let journal = self.clone();
        work_queue::submit_work_func(move || journal.run(None), WorkPriority::Normal);
    }

    fn run(self: &Arc<Self>, sync_end: Option<usize>) {
        loop {
            let (offset, bytes, submission) = {
                let mut s = self.stream.lock();
                if self.stalled.load(Ordering::Acquire) || s.transfer_error.is_some() {
                    s.transferring = false;
                    return;
                }
                let Some(bytes) = s.pending.front() else {
                    s.transferring = false;
                    return;
                };
                (s.released, bytes.clone(), s.submissions)
            };
            let result = self.transfer(offset, &bytes);
            let mut s = self.stream.lock();
            match result {
                Ok(()) => {
                    s.pending.pop_front();
                    s.released = offset + bytes.len();
                    s.recycle(bytes);
                    if s.pressure == Some(s.released) {
                        s.pressure = None;
                        if !s.publishing && s.released > s.acknowledged {
                            s.publishing = true;
                            let previous = s.published;
                            let target = s.released;
                            let journal = self.clone();
                            work_queue::submit_work_func(
                                move || {
                                    // A later sync retries an unacknowledged prefix.
                                    let _ = journal.finish_publication(previous, target);
                                },
                                WorkPriority::Normal,
                            );
                        }
                    }
                }
                // A killed inline caller leaves its segment for the worker.
                Err(err) if sync_end.is_some() && err.error() == Errno::EINTR => {}
                Err(err) if s.submissions == submission => s.transfer_error = Some(err),
                Err(_) => {}
            }
            if let Some(end) = sync_end {
                debug_assert!(s.released <= end);
                // Leave concurrent suffixes and raced retries to the worker.
                s.transferring = false;
                self.start(&mut s);
                drop(s);
                self.progress.wake_all();
                return;
            }
            drop(s);
            self.progress.wake_all();
        }
    }

    fn offer_blocks(&self, request: &[u8], range: Range<usize>) -> Result<()> {
        Self::bounded_io(|wait| {
            self.session
                .start_wal_append(handoff::INSTALL, request, wait)?
                .wait(wait)
                .map_err(Error::from)
        })?;
        self.stream.lock().handoff.as_mut().unwrap().confirm(range);
        Ok(())
    }

    fn handoff(&self, end: usize) {
        let mut request = Vec::new();
        loop {
            let range = self
                .stream
                .lock()
                .handoff
                .as_mut()
                .and_then(|t| t.next(end, MAPPED_BYTES, &mut request));
            let Some(range) = range else { return };
            // Never hold the stream mutex while workers need it for transfers.
            let multiple = range.len() > 1;
            match self.offer_blocks(&request, range) {
                Err(e) if matches!(e.error(), Errno::ETIMEDOUT | Errno::EINTR) => return,
                Err(e) if multiple && e.error() == Errno::ESTALE => {
                    if !handoff::retry_blocks(end, &mut request, |id, bytes| {
                        match self.offer_blocks(bytes, id..id + 1) {
                            Ok(()) => true,
                            Err(e) => !matches!(e.error(), Errno::ETIMEDOUT | Errno::EINTR),
                        }
                    }) {
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    fn release_dead(&self, end: usize) {
        let mut s = self.stream.lock();
        if end - s.scanned < RECLAIM_INTERVAL {
            return;
        }
        if let Some(request) = s.pending_release.take() {
            let poll = |_: &WaitQueue, ready: &mut dyn FnMut() -> bool| ready();
            if matches!(request.wait(&poll), Err(FuseError::TimedOut)) {
                s.pending_release = Some(request);
                return;
            }
        }
        s.track_complete_blocks(end);
        let mut first = MAPPED_BYTES / WAL_BLOCK;
        let mut batch = [0u8; RELEASE_BATCH * 8];
        loop {
            let mut len = 0;
            for id in s.dead_blocks(first).take(RELEASE_BATCH) {
                batch[len..len + 8].copy_from_slice(&(id as u64).to_le_bytes());
                len += 8;
                first = id + 1;
            }
            if len == 0 {
                return;
            }
            drop(s);
            // Dead block IDs are never reused. Keep unacknowledged hints for retry.
            let release = Self::bounded_io(|wait| {
                let request = self
                    .session
                    .start_wal_append(WAL_RELEASE, &batch[..len], wait)?;
                let result = request.wait(wait);
                if matches!(result, Err(FuseError::TimedOut)) {
                    self.stream.lock().pending_release = Some(request);
                }
                result.map_err(Error::from)
            });
            if release.is_err() {
                return;
            }
            s = self.stream.lock();
            for id in batch[..len].chunks_exact(8) {
                let id = u64::from_le_bytes(id.try_into().unwrap()) as usize;
                s.blocks.remove(&id);
                if let Some(t) = &mut s.handoff {
                    t.forget(id);
                }
            }
        }
    }

    fn publish(&self, previous: usize, end: usize) -> Result<()> {
        Self::bounded_io(|wait| self.publish_with(previous, end, wait))
    }

    fn publish_with(&self, previous: usize, end: usize, wait: &WalWait<'_>) -> Result<()> {
        let complete = |request: WalSync| {
            let result = request.wait(wait);
            if matches!(result, Err(FuseError::TimedOut)) {
                self.stream.lock().pending_sync = Some(request);
            }
            result.map_err(Error::from)
        };

        // The host reads the shared cursor during dispatch. Resolve any previous
        // request before changing it, even when the old caller no longer exists.
        let pending = self.stream.lock().pending_sync.take();
        if let Some(request) = pending {
            complete(request)?;
            if end == previous {
                return Ok(());
            }
        }
        // A data transfer may have stalled while the prior barrier was pending.
        if self.stalled.load(Ordering::Acquire) {
            return_errno!(Errno::ETIMEDOUT);
        }
        if end > previous {
            #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
            crate::device::publish_wal_cursor(previous, end)?;
            #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
            return_errno!(Errno::EOPNOTSUPP);
            self.stream.lock().published = end;
        }
        let request = self.session.start_wal_sync(wait)?;
        super::super::copy_stats::REQUESTS.fetch_add(1, Ordering::Relaxed);
        complete(request)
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
            Self::bounded_io(|wait| {
                let pending = self.stream.lock().pending_append.take();
                let request = match pending {
                    Some(request) => request,
                    None => self.session.start_wal_append(
                        (offset + mapped) as u64,
                        &bytes[mapped..],
                        wait,
                    )?,
                };
                let result = request.wait(wait);
                if matches!(result, Err(FuseError::TimedOut)) {
                    self.stream.lock().pending_append = Some(request);
                }
                result.map_err(Error::from)
            })?;
        }
        Ok(())
    }

    pub(super) fn in_spool(&self, offset: usize, len: usize) -> bool {
        offset >= MAPPED_BYTES && offset + len <= self.stream.lock().released
    }

    pub(super) fn read(&self, offset: usize, dst: &mut [u8]) -> Result<()> {
        self.read_into(offset, VmWriter::from(dst))
    }

    pub(super) fn read_into(
        &self,
        offset: usize,
        mut dst: VmWriter<'_, ostd::mm::Infallible>,
    ) -> Result<()> {
        let s = self.stream.lock();
        let len = dst.avail();
        let end = offset
            .checked_add(len)
            .filter(|&end| end <= s.end)
            .ok_or(Errno::EIO)?;
        let handoff_enabled = s.handoff.is_some();
        let stored = s.released.saturating_sub(offset).min(len);
        if stored < len {
            let mut tail = dst.clone_exclusive();
            tail.skip(stored);
            let mut base = s.released;
            for bytes in s
                .pending
                .iter()
                .map(|seg| seg.as_slice())
                .chain(core::iter::once(s.tail.as_slice()))
            {
                let from = offset.max(base);
                let to = end.min(base + bytes.len());
                if from < to {
                    tail.write(&mut VmReader::from(&bytes[from - base..to - base]));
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
            {
                let mut prefix = dst.clone_exclusive();
                prefix.limit(mapped);
                crate::device::read_wal_bytes(offset, prefix)?;
            }
            #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
            return_errno!(Errno::EOPNOTSUPP);
        }
        if stored == mapped {
            return Ok(());
        }
        let mut pos = offset + mapped;
        if self.stalled.load(Ordering::Acquire) {
            return_errno!(Errno::ETIMEDOUT);
        }
        dst.limit(stored).skip(mapped);
        let result = Self::bounded_io(|wait| {
            while dst.has_avail() {
                let (addr, len) = if handoff_enabled {
                    let addr = self.stream.lock().handoff.as_ref().unwrap().address(pos);
                    (addr, dst.avail().min(WAL_BLOCK - pos % WAL_BLOCK))
                } else {
                    (pos as u64, dst.avail().min(TRANSFER))
                };
                self.session
                    .wal_read(addr, dst.clone_exclusive().limit(len), wait)?;
                dst.skip(len);
                pos += len;
            }
            Ok(())
        });
        if matches!(&result, Err(e) if e.error() == Errno::ETIMEDOUT) {
            self.mark_stalled();
        }
        result
    }
}

pub(super) struct WriteReservation<'a> {
    journal: &'a Arc<Journal>,
    remaining: QueueSpace,
    pub(super) payload: Vec<u8>,
}

impl WriteReservation<'_> {
    pub(super) fn replace_last(&self, object: u64, offset: u64) -> Result<Option<Payload>> {
        let mut s = self.journal.stream.lock();
        if self.journal.stalled.load(Ordering::Acquire) {
            return_errno!(Errno::ETIMEDOUT);
        }
        Ok(s.replace_last(object, offset, &self.payload).map(|start| {
            s.pin_write(
                start + super::wal_namespace::wire::WRITE_PAYLOAD_OFFSET,
                self.payload.len(),
                Some(object),
                offset,
            )
        }))
    }

    pub(super) fn append(&mut self, frame: &[u8]) -> Result<()> {
        let mut s = self
            .journal
            .acquire_frame(frame.len(), QueueRequest::UseReservation)?;
        debug_assert!(self.remaining.segments > 0 && frame.len() <= self.remaining.bytes);
        self.journal.append_locked(&mut s, frame)?;
        let spent = QueueSpace {
            bytes: frame.len(),
            segments: 1,
        };
        self.remaining.release(spent);
        s.reserved.release(spent);
        Ok(())
    }
}

impl Drop for WriteReservation<'_> {
    fn drop(&mut self) {
        let mut s = self.journal.stream.lock();
        s.reserved.release(self.remaining);
        if self.payload.capacity() > s.spare_payload.capacity() {
            core::mem::swap(&mut self.payload, &mut s.spare_payload);
        }
        drop(s);
        self.journal.progress.wake_all();
    }
}

#[cfg(ktest)]
mod reservation_tests {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn handoff_clips_overwritten_and_truncated_bytes_across_blocks() {
        let stream = Mutex::new(Stream {
            handoff: Some(handoff::Tracker::default()),
            ..Stream::default()
        });
        let mut edits = Extents::default();
        let pos = MAPPED_BYTES + WAL_BLOCK - 10;
        let new = pos + 200;
        let base = stream.lock().pin_write(pos, 20, Some(7), 0);
        edits.replace(0..20, base, &stream);
        let patch = stream.lock().pin_write(new, 4, Some(7), 8);
        edits.replace(8..12, patch, &stream);
        edits.truncate(16, &stream);
        let mut data = Vec::new();
        let through = MAPPED_BYTES + WAL_BLOCK * 2;
        let mut guard = stream.lock();
        let tracker = guard.handoff.as_mut().unwrap();
        assert_eq!(tracker.next(through, MAPPED_BYTES, &mut data), Some(16..18));
        let records = data[handoff::HEADER..]
            .chunks_exact(8)
            .map(|n| u64::from_le_bytes(n.try_into().unwrap()) as usize)
            .collect::<Vec<_>>();
        assert_eq!(records, [pos, 8, 7, 0, pos + 12, 4, 7, 12, new, 4, 7, 8]);
    }

    #[ktest]
    fn only_complete_unpinned_blocks_before_the_barrier_can_be_released() {
        let mut s = Stream::default();
        let first = MAPPED_BYTES / WAL_BLOCK;
        let mut edits = Extents::default();
        let end = MAPPED_BYTES + 3 * WAL_BLOCK + 1;
        let payload = s.pin(MAPPED_BYTES + WAL_BLOCK - 2, 4);
        s.track_complete_blocks(end);
        assert_eq!(s.dead_blocks(first).collect::<Vec<_>>(), vec![first + 2]);
        s.blocks.remove(&(first + 2));
        let stream = Mutex::new(Stream::default());
        edits.replace(0..4, payload, &stream);
        edits.replace(1..3, s.pin(end, 2), &stream);
        edits.truncate(3, &stream);
        assert!(s.dead_blocks(first).next().is_none());
        assert_eq!(
            edits.parts(0..1).next().unwrap().1,
            MAPPED_BYTES + WAL_BLOCK - 2
        );
        drop(edits);
        assert_eq!(
            s.dead_blocks(first).collect::<Vec<_>>(),
            vec![first, first + 1]
        );
        s.track_complete_blocks(end + WAL_BLOCK);
        assert_eq!(
            s.dead_blocks(first + 2).collect::<Vec<_>>(),
            vec![first + 3]
        );
    }

    #[ktest]
    fn only_an_idle_sync_claims_a_single_tail() {
        let mut s = Stream::default();
        assert!(!s.seal_for_sync());
        s.tail.push(1);
        assert!(s.seal_for_sync());
        assert!(s.transferring);
        s.tail.push(2);
        assert!(!s.seal_for_sync());
        s.transferring = false;
        s.tail.push(3);
        assert!(!s.seal_for_sync());
        assert_eq!(s.pending.len(), 3);
        assert_eq!(s.acknowledged, 0);
        assert_eq!(s.released, 0);
    }

    #[ktest]
    fn pressure_seals_data_once_without_granting_credit() {
        let mut s = Stream {
            end: ROOT_WAL_MAX_BYTES / 2 - 1,
            tail: vec![1],
            ..Default::default()
        };
        assert!(!s.request_checkpoint());
        s.tail.push(2);
        s.end += 1;
        assert!(s.request_checkpoint());
        assert_eq!(s.pressure, Some(s.end));
        assert!(s.tail.is_empty());
        assert_eq!(s.pending.front().unwrap().as_slice(), &[1, 2]);
        s.tail.push(3);
        s.end += 1;
        assert!(!s.request_checkpoint());
        s.pressure = None;
        s.publishing = true;
        assert!(!s.request_checkpoint());
        assert_eq!(s.acknowledged, 0);
    }

    #[ktest]
    fn only_a_barrier_acknowledgement_restores_budget() {
        let mut s = Stream {
            end: ROOT_WAL_MAX_BYTES,
            published: ROOT_WAL_MAX_BYTES,
            ..Default::default()
        };
        assert!(!s.fits(1));
        assert!(s.admission(1).unwrap().is_err());
        s.pressure = Some(s.end);
        assert!(s.admission(1).is_none());
        s.pressure = None;
        s.publishing = true;
        assert!(s.admission(1).is_none());
        s.publishing = false;
        assert!(s.admission(1).unwrap().is_err());
        s.acknowledged = 123;
        assert!(s.admission(123).unwrap().is_ok());
        assert!(s.fits(123));
        assert!(!s.fits(124));
        s.end = usize::MAX;
        assert!(!s.fits(1));
    }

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
    fn failed_tail_growth_preserves_frames_and_queue_credit() {
        for len in [TRANSFER / 2, TRANSFER - 2] {
            let mut s = Stream {
                tail: vec![1; len],
                ..Default::default()
            };
            let frame = [2; 8];
            let limited = |v: &mut Vec<u8>, n: usize| {
                if v.len() + n > 4 {
                    return_errno!(Errno::ENOMEM);
                }
                reserve_transfer(v, n)
            };
            assert!(s.buffer_frame(&frame, limited).is_err());
            assert!(s.pending.is_empty());
            assert_eq!(s.tail.len(), len);
            assert!(
                s.buffer_frame(&frame, |v, n| {
                    if v.len() + n > TRANSFER / 2 {
                        return_errno!(Errno::ENOMEM);
                    }
                    reserve_transfer(v, n)
                })
                .unwrap()
            );
            assert_eq!(s.pending.len(), 1);
            assert_eq!(s.pending[0].len(), len);
            assert!(s.pending[0].iter().all(|&x| x == 1));
            assert_eq!(s.tail.as_slice(), &frame);
        }
    }

    #[ktest]
    fn recycled_transfer_preserves_prefix_without_allocating_large_buffers() {
        let mut s = Stream {
            tail: vec![1; 8],
            ..Default::default()
        };
        let bytes = Arc::new(vec![3; TRANSFER]);
        s.recycle(bytes.clone());
        assert!(s.spare.iter().all(|v| v.capacity() == 0));
        s.recycle(bytes);
        let frame = vec![2; CHUNK_BYTES];
        let small_only = |buf: &mut Vec<u8>, n: usize| {
            if buf.len() + n > 4096 {
                return_errno!(Errno::ENOMEM);
            }
            reserve_transfer(buf, n)
        };
        assert!(!s.buffer_frame(&frame, small_only).unwrap());
        assert_eq!(&s.tail[..8], &[1; 8]);
        assert_eq!(&s.tail[8..], frame.as_slice());
        assert!(s.pending.is_empty());
    }

    #[ktest]
    fn concurrent_credits_leave_metadata_room_and_release_independently() {
        let mut s = Stream::default();
        let credit = QueueSpace::for_write(MAX_RESERVED_WRITE).unwrap();
        let mut count = 0;
        while s.reserve(credit) {
            count += 1;
        }
        assert!(count > 1);
        assert!(s.has_space(QueueSpace {
            bytes: TRANSFER + MAX_FRAME,
            segments: 2,
        }));
        s.reserved.release(credit);
        assert_eq!(s.reserved.bytes, (count - 1) * credit.bytes);
        assert_eq!(s.reserved.segments, (count - 1) * credit.segments);
        assert!(s.reserve(credit));
    }

    #[ktest]
    fn sealed_and_split_frames_cannot_be_rewritten() {
        let mut s = Stream {
            end: 100,
            tail: vec![0; 60],
            last_frame_len: 100,
            ..Default::default()
        };
        assert!(s.replace_last(1, 0, &[1; 35]).is_none());
        s.seal();
        assert!(s.replace_last(1, 0, &[2; 35]).is_none());
        assert_eq!(s.pending.front().unwrap().as_slice(), &[0; 60]);
    }

    #[ktest]
    fn sealing_a_tail_cannot_consume_reserved_space() {
        let reserved = QueueSpace::for_write(MAX_RESERVED_WRITE).unwrap();
        let mut s = Stream {
            end: MAPPED_BYTES,
            tail: vec![0; TRANSFER],
            reserved,
            ..Default::default()
        };
        let fits = QueueSpace {
            bytes: BUFFER_BYTES - s.end - reserved.bytes,
            segments: MAX_SEGMENTS - reserved.segments - 1,
        };
        let too_many = QueueSpace {
            segments: fits.segments + 1,
            ..fits
        };
        for seal in [false, true] {
            if seal {
                s.seal();
            }
            assert!(s.has_space(fits));
            assert!(!s.has_space(too_many));
            assert_eq!(s.end, MAPPED_BYTES);
        }
    }
}

#[derive(Default)]
pub(super) struct Extents {
    ranges: BTreeMap<usize, (usize, Payload)>,
    pages: usize,
}

impl Extents {
    pub(super) fn allocated_pages(&self) -> usize {
        self.pages
    }

    fn split(&mut self, at: usize, stream: &Mutex<Stream>) {
        if let Some((&start, (end, source))) = self.ranges.range_mut(..at).next_back()
            && *end > at
        {
            let mut right = (*end, source.clone());
            right.1.offset += at - start;
            if let Some(live) = &source.live {
                let tracker = &mut stream.lock().handoff;
                right.1.live = Some(tracker.as_mut().unwrap().split(
                    live,
                    right.1.offset,
                    source.offset + (*end - start),
                ));
            }
            *end = at;
            self.ranges.insert(at, right);
        }
    }

    fn replace(&mut self, range: Range<usize>, source: Payload, stream: &Mutex<Stream>) {
        // An append can share only its first page with the preceding extent.
        let last_end = self.ranges.last_key_value().map_or(0, |(_, &(end, _))| end);
        if range.start >= last_end {
            let first_new = (range.start / PAGE_SIZE).max(last_end.div_ceil(PAGE_SIZE));
            self.pages += range.end.div_ceil(PAGE_SIZE) - first_new;
            self.ranges.insert(range.start, (range.end, source));
            return;
        }
        self.pages += (range.start / PAGE_SIZE..range.end.div_ceil(PAGE_SIZE))
            .filter(|idx| {
                self.last_overlap(idx * PAGE_SIZE..(idx + 1) * PAGE_SIZE)
                    .is_none()
            })
            .count();
        self.split(range.start, stream);
        self.split(range.end, stream);
        while let Some((&key, _)) = self.ranges.range(range.clone()).next() {
            self.ranges.remove(&key);
        }
        self.ranges.insert(range.start, (range.end, source));
    }

    fn truncate(&mut self, at: usize, stream: &Mutex<Stream>) {
        self.split(at, stream);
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

    /// The last intersecting extent, clipped like `parts`. A full match
    /// supplies the journal offset without a second tree lookup.
    pub(super) fn last_overlap(&self, range: Range<usize>) -> Option<(Range<usize>, usize)> {
        let (&start, (end, source)) = self.ranges.range(..range.end).next_back()?;
        if *end <= range.start {
            return None;
        }
        let from = start.max(range.start);
        Some((from..(*end).min(range.end), source.offset + (from - start)))
    }

    // Stop at holes, reversed log offsets or more than 1/8 extra bytes.
    pub(super) fn read_span(
        first: Range<usize>,
        source: usize,
        rest: impl Iterator<Item = (Range<usize>, usize)>,
    ) -> (usize, usize) {
        let mut span = first.len();
        let mut end = first.end;
        for (next, offset) in rest {
            if next.start != end || offset < source + span {
                break;
            }
            let len = offset - source + next.len();
            let payload = next.end - first.start;
            if len > TRANSFER || len - payload > payload / 8 {
                break;
            }
            span = len;
            end = next.end;
        }
        (end, span)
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
            .map(move |(&start, (end, source))| {
                let from = start.max(range.start);
                (from..(*end).min(range.end), source.offset + (from - start))
            })
    }
}
