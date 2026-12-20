// SPDX-License-Identifier: MPL-2.0

//! Server-issued FUSE open handles for `virtiofs`.

use aster_fuse::{FuseFileHandle, FuseNodeId, FuseOpenFlags, ops::release::ReleaseOptions};

use super::fs::VirtioFs;
use crate::{
    fs::file::{AccessMode, StatusFlags},
    prelude::*,
    thread::work_queue::{self, WorkPriority},
};

/// A server-issued FUSE open handle.
///
/// This object owns `fh` returned by `FUSE_OPEN` or `FUSE_OPENDIR`.
pub(super) struct VirtioFsOpenHandle {
    fh: FuseFileHandle,
    nodeid: FuseNodeId,
    access_mode: AccessMode,
    status_flags: StatusFlags,
    open_flags: FuseOpenFlags,
    fs: Weak<VirtioFs>,
    release_options: ReleaseOptions,
}

impl VirtioFsOpenHandle {
    pub(super) fn new(
        fh: FuseFileHandle,
        nodeid: FuseNodeId,
        access_mode: AccessMode,
        status_flags: StatusFlags,
        open_flags: FuseOpenFlags,
        fs: Weak<VirtioFs>,
        release_options: ReleaseOptions,
    ) -> Arc<Self> {
        Arc::new(Self {
            fh,
            nodeid,
            access_mode,
            status_flags,
            open_flags,
            fs,
            release_options,
        })
    }

    /// Returns the FUSE file handle (`fh`) issued by the server.
    pub(super) fn fh(&self) -> FuseFileHandle {
        self.fh
    }

    pub(super) fn nodeid(&self) -> FuseNodeId {
        self.nodeid
    }

    /// Returns the composite file flags (access mode | status flags).
    pub(super) fn file_flags(&self) -> u32 {
        self.access_mode as u32 | self.status_flags.bits()
    }

    /// Returns the access mode.
    pub(super) fn access_mode(&self) -> AccessMode {
        self.access_mode
    }

    /// Returns the `FUSE_OPEN` reply flags.
    pub(super) fn open_flags(&self) -> FuseOpenFlags {
        self.open_flags
    }
}

impl Drop for VirtioFsOpenHandle {
    fn drop(&mut self) {
        let fs = self.fs.clone();
        let nodeid = self.nodeid;
        let fh = self.fh;
        // FIXME: `FUSE_RELEASE` should use the current status flags from the
        // owning file description. `VirtioFsOpenHandle` can outlive that
        // context, so release currently uses the flags captured at open time.
        let file_flags = self.file_flags();
        let release_options = self.release_options;

        work_queue::submit_work_func(
            move || {
                // If the filesystem has been unmounted, the release operation is skipped.
                // Reference: <https://github.com/libfuse/libfuse/blob/master/include/fuse_lowlevel.h#L664>.
                let Some(fs) = fs.upgrade() else {
                    return;
                };

                if let Err(err) = fs
                    .session()
                    .release(nodeid, fh, file_flags, release_options)
                {
                    warn!("virtiofs release failed for inode {:?}: {:?}", nodeid, err);
                }
            },
            WorkPriority::Normal,
        );
    }
}

/// Open handles that have been opened on a virtio-fs inode.
pub(super) struct OpenHandles {
    handles: Mutex<HandleLists>,
}

#[derive(Default)]
struct HandleLists {
    readable: Vec<Weak<VirtioFsOpenHandle>>,
    writable: Vec<Weak<VirtioFsOpenHandle>>,
}

fn register<T>(list: &mut Vec<Weak<T>>, handle: &Arc<T>) {
    // Leave headroom after pruning so churn near capacity cannot force a scan per open.
    if list.len() == list.capacity() {
        list.retain(|entry| entry.strong_count() != 0);
        list.reserve(list.len().max(1));
    }
    list.push(Arc::downgrade(handle));
}

fn newest<T>(list: &mut Vec<Weak<T>>) -> Option<Arc<T>> {
    loop {
        if let Some(handle) = list.last()?.upgrade() {
            return Some(handle);
        }
        list.pop();
    }
}

impl OpenHandles {
    pub(super) fn new() -> Self {
        Self {
            handles: Mutex::new(HandleLists::default()),
        }
    }

    /// Indexes an open under each operation it can serve.
    pub(super) fn insert(&self, handle: &Arc<VirtioFsOpenHandle>) {
        let mut handles = self.handles.lock();

        if handle.access_mode.is_readable() {
            register(&mut handles.readable, handle);
        }
        if handle.access_mode.is_writable() {
            register(&mut handles.writable, handle);
        }
    }

    /// Finds a readable handle, if any.
    pub(super) fn find_readable_handle(&self) -> Option<Arc<VirtioFsOpenHandle>> {
        newest(&mut self.handles.lock().readable)
    }

    /// Finds a writable handle, if any.
    pub(super) fn find_writable_handle(&self) -> Option<Arc<VirtioFsOpenHandle>> {
        newest(&mut self.handles.lock().writable)
    }
}

#[cfg(ktest)]
mod tests {
    use ostd::prelude::ktest;

    use super::*;

    #[ktest]
    fn closed_handles_do_not_displace_live_ones() {
        let mut list = Vec::new();
        let first = Arc::new(1);
        register(&mut list, &first);
        for _ in 0..1024 {
            register(&mut list, &Arc::new(2));
        }
        assert!(list.len() < 16);
        assert!(Arc::ptr_eq(&newest(&mut list).unwrap(), &first));
        assert_eq!(list.len(), 1);
        drop(first);
        assert!(newest(&mut list).is_none());
    }
}
