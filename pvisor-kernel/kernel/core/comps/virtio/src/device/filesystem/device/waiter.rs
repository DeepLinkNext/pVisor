// SPDX-License-Identifier: MPL-2.0

//! Waitable reply state for submitted FUSE requests.
//!
//! This module defines [`FuseWaiter`], which lets synchronous callers block for
//! a FUSE reply and lets asynchronous users integrate a request into an
//! [`io_util::batch::IoBatch`].

use aster_fuse::{FuseCompletion, FuseError, FuseOperation, FuseStatus, ReplyHeader};
use io_util::{IoError, batch::IoCompletion};
use ostd::{
    mm::io::util::HasVmReaderWriter,
    sync::{LocalIrqDisabled, SpinLock, WaitQueue},
};
use smallvec::SmallVec;

use crate::device::filesystem::pool::FuseReplyBuf;

/// Reply buffers owned by one submitted FUSE request.
pub(super) struct ReplyBufs {
    header: Option<FuseReplyBuf>,
    payload: SmallVec<[FuseReplyBuf; 1]>,
}

impl ReplyBufs {
    /// Creates a reply-buffer set with an optional reply header.
    pub(super) fn new(header: Option<FuseReplyBuf>) -> Self {
        Self {
            header,
            payload: SmallVec::new(),
        }
    }

    /// Adds a payload buffer after the reply header.
    pub(super) fn push_payload(&mut self, payload: FuseReplyBuf) {
        debug_assert!(self.header.is_some());
        self.payload.push(payload);
    }

    /// Returns whether no reply buffer is expected.
    pub(super) fn is_empty(&self) -> bool {
        self.header.is_none()
    }

    /// Returns the FUSE reply header buffer.
    pub(super) fn reply_header_buf(&self) -> Result<&FuseReplyBuf, FuseError> {
        self.header.as_ref().ok_or(FuseError::MalformedResponse)
    }

    /// Returns payload buffers in virtqueue descriptor order.
    pub(super) fn payload_bufs(&self) -> &[FuseReplyBuf] {
        &self.payload
    }

    /// Returns the reply buffers in virtqueue descriptor order.
    pub(super) fn iter(&self) -> impl Iterator<Item = &FuseReplyBuf> {
        self.header.iter().chain(self.payload.iter())
    }

    /// Returns the only payload buffer used by typed reply parsers.
    ///
    /// `FUSE_INIT` and other fixed typed replies may use a separate payload
    /// buffer. With no separate payload, parsing continues after the header.
    /// A `FUSE_READ` reply may use several page buffers, but
    /// [`FuseOperation::parse_reply`] is not a scatter-gather parser. Rejecting
    /// more than one payload prevents it from silently parsing only the first
    /// fragment.
    fn single_payload(&self) -> Result<Option<&FuseReplyBuf>, FuseError> {
        match self.payload_bufs() {
            [] => Ok(None),
            [payload] => Ok(Some(payload)),
            [..] => Err(FuseError::MalformedResponse),
        }
    }
}

/// A waiter for one submitted FUSE request.
#[must_use]
pub struct FuseWaiter {
    pub(super) trace_id: u64,
    /// Reply buffers in virtqueue descriptor order. The first buffer is the
    /// [`ReplyHeader`] whenever a reply is expected.
    reply_bufs: ReplyBufs,
    status: SpinLock<FuseStatus, LocalIrqDisabled>,
    wait_queue: WaitQueue,
}

impl FuseWaiter {
    /// Creates a waiter for a request's reply buffers.
    pub(super) fn new(reply_bufs: ReplyBufs) -> Self {
        Self {
            trace_id: 0,
            reply_bufs,
            status: SpinLock::new(FuseStatus::Pending),
            wait_queue: WaitQueue::new(),
        }
    }

    /// Parses a typed FUSE operation reply from the payload bytes.
    pub(super) fn parse_reply<Op: FuseOperation>(
        &self,
        payload_len: usize,
    ) -> Result<Op::Output, FuseError> {
        let mut reader = if let Some(payload_buf) = self.reply_bufs.single_payload()? {
            payload_buf.reader().unwrap()
        } else {
            let header_buf = self.reply_bufs.reply_header_buf()?;
            let mut reader = header_buf.reader().unwrap();
            reader.skip(size_of::<ReplyHeader>());
            reader
        };

        Op::parse_reply(payload_len, &mut reader)
    }

    /// Waits until the FUSE request completes.
    ///
    /// # Locking
    ///
    /// This method may sleep. Callers must not call it while holding a
    /// spinlock, IRQ-disabled guard, or any other lock that cannot be held
    /// across sleep.
    pub(super) fn wait(&self) -> FuseCompletion {
        self.wait_with(&super::wait_for_request)
            .unwrap_or_else(|_| {
                // Direct page DMA may still be live. Returning would let callers
                // unlock and reuse those pages without a device reset.
                ostd::error!("virtio-fs completion deadline expired with outstanding DMA");
                ostd::power::poweroff(ostd::power::ExitCode::Failure)
            })
    }

    pub(super) fn wait_with(&self, wait: &super::WalWait<'_>) -> Result<FuseCompletion, FuseError> {
        let mut completed = None;
        let ready = &mut || {
            completed = self.status.lock().has_completed();
            completed.is_some()
        };
        if !wait(&self.wait_queue, ready) {
            // The queue owns the submitted request (and all DMA buffers) until used.
            return Err(FuseError::TimedOut);
        }
        self.trace(super::RequestEvent::Resume);
        Ok(completed.unwrap())
    }

    pub(super) fn trace(&self, event: super::RequestEvent) {
        if self.trace_id != 0 {
            super::REQUEST_TRACE.get().unwrap()(self.trace_id, event);
        }
    }

    /// Records completion and wakes waiters.
    pub(super) fn wake_completed(&self, completion: FuseCompletion) {
        self.trace(super::RequestEvent::Complete);
        let should_wake = {
            let mut current_status = self.status.lock();
            if !current_status.is_pending() {
                false
            } else {
                *current_status = FuseStatus::Completed(completion);
                true
            }
        };

        if should_wake {
            self.wait_queue.wake_all();
        }
    }

    /// Returns reply DMA buffers that hold the FUSE reply.
    pub(super) fn reply_bufs(&self) -> &ReplyBufs {
        &self.reply_bufs
    }
}

impl IoCompletion for FuseWaiter {
    fn wait(&self) -> Result<(), IoError> {
        match self.wait() {
            FuseCompletion::Complete(_) => Ok(()),
            FuseCompletion::ShortWrite { .. }
            | FuseCompletion::MalformedResponse
            | FuseCompletion::RemoteError(_) => Err(IoError::Failed),
        }
    }
}

#[cfg(ktest)]
mod test {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn timeout_does_not_consume_a_late_completion() {
        let waiter = FuseWaiter::new(ReplyBufs::new(None));
        assert!(matches!(
            waiter.wait_with(&|_, ready| ready()),
            Err(FuseError::TimedOut)
        ));
        waiter.wake_completed(FuseCompletion::Complete(7));
        assert_eq!(waiter.wait(), FuseCompletion::Complete(7));
    }

    #[ktest]
    fn short_write_is_not_completed_io() {
        let waiter = FuseWaiter::new(ReplyBufs::new(None));
        waiter.wake_completed(FuseCompletion::ShortWrite {
            payload_len: 8,
            written: 2048,
        });
        assert!(matches!(IoCompletion::wait(&waiter), Err(IoError::Failed)));
    }
}
