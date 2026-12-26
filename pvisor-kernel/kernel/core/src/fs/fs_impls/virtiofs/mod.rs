// SPDX-License-Identifier: MPL-2.0

//! Virtio-fs filesystem support backed by FUSE requests.

mod clean_pages;
mod data_object;
mod dir;
mod dir_index;
mod file;
mod fs;
pub(crate) use fs::reclaim_for_fault;
mod image_index;
mod inode;
mod open_handle;
mod pvisor_ioctl;
mod wal_file;
pub(super) use wal_file::stage_copy_up_attributes;
#[allow(dead_code)] // The decoder and producer-only API are exercised by host probes.
mod wal_namespace;
#[cfg(target_arch = "x86_64")]
pub(crate) use wal_namespace::{FORK_SEED_OFFSET, ROOT_MASK_OFFSET};
mod wal_stage;
pub(super) use wal_stage::copy_up_image_directory;
mod wal_stream;

use core::time::Duration;

use aster_fuse::FuseError;

use crate::{
    prelude::{Errno, Error},
    time::{Clock, clocks::MonotonicCoarseClock},
};

pub(super) fn init() {
    aster_virtio::device::filesystem::device::set_request_wait(|queue, ready| {
        use crate::time::wait::WaitTimeout;

        queue
            .wait_until_or_timeout(|| ready().then_some(()), &Duration::from_secs(120))
            .is_ok()
    });
    aster_virtio::device::filesystem::device::set_request_credentials(|| {
        use crate::process::posix_thread::AsPosixThread;
        let Some(task) = ostd::task::Task::current() else {
            return (0, 0, 0);
        };
        let Some(thread) = task.as_posix_thread() else {
            return (0, 0, 0);
        };
        let credentials = thread.credentials();
        (
            credentials.fsuid().into(),
            credentials.fsgid().into(),
            thread.tid(),
        )
    });
    crate::fs::vfs::registry::register(&fs::VIRTIOFS_TYPE).unwrap();
}

impl From<FuseError> for Error {
    fn from(error: FuseError) -> Self {
        match error {
            FuseError::ResourceAlloc(error) => Error::from(error),
            FuseError::MalformedResponse => {
                Error::with_message(Errno::EIO, "malformed virtiofs response")
            }
            FuseError::PageFault => Error::with_message(Errno::EFAULT, "page fault in virtiofs"),
            FuseError::TimedOut => {
                Error::with_message(Errno::ETIMEDOUT, "virtiofs request stalled")
            }
            FuseError::RemoteError(code) => {
                let errno = code
                    .checked_neg()
                    .and_then(|code| Errno::try_from(code).ok())
                    .unwrap_or(Errno::EIO);
                Error::with_message(errno, "filesystem request failed")
            }
            FuseError::BufferTooSmall | FuseError::LengthOverflow => {
                Error::with_message(Errno::EIO, "FUSE protocol encoding error")
            }
        }
    }
}

/// Computes the absolute monotonic deadline when a FUSE cache entry expires.
fn valid_until(secs: u64, nsecs: u32) -> Duration {
    let extra_secs = (nsecs / 1_000_000_000) as u64;
    let nanos = (nsecs % 1_000_000_000) as u64;
    let valid_duration = Duration::from_secs(secs.saturating_add(extra_secs))
        .saturating_add(Duration::from_nanos(nanos));

    MonotonicCoarseClock::get()
        .read_time()
        .saturating_add(valid_duration)
}
