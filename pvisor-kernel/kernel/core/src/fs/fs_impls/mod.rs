// SPDX-License-Identifier: MPL-2.0

//! Concrete file system implementations.
//!
//! This module contains all the specific file system implementations supported by the kernel.

use crate::{
    fs::file::InodeMode,
    prelude::*,
    process::{Gid, Uid, posix_thread::AsPosixThread},
    thread::Thread,
};

fn current_fs_ids() -> (Uid, Gid) {
    Thread::current()
        .and_then(|thread| {
            let credentials = thread.as_posix_thread()?.credentials();
            Some((credentials.fsuid(), credentials.fsgid()))
        })
        .unwrap_or((Uid::new_root(), Gid::new_root()))
}

/// tmpfs resolves defaults at mount time, devpts at PTY creation time.
struct MountPermissions {
    mode: InodeMode,
    uid: Option<Uid>,
    gid: Option<Gid>,
}

impl MountPermissions {
    fn new(mode: InodeMode) -> Self {
        Self {
            mode,
            uid: None,
            gid: None,
        }
    }

    fn parse_option(&mut self, option: &str) -> Result<bool> {
        if let Some(value) = option.strip_prefix("mode=") {
            self.mode = Self::parse_mode(value)?;
        } else if let Some(value) = option.strip_prefix("uid=") {
            self.uid = Some(Uid::new(Self::parse_id(value)?));
        } else if let Some(value) = option.strip_prefix("gid=") {
            self.gid = Some(Gid::new(Self::parse_id(value)?));
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    fn parse_mode(value: &str) -> Result<InodeMode> {
        let bits = u32::from_str_radix(value, 8).map_err(|_| Errno::EINVAL)?;
        Ok(InodeMode::from_bits_truncate(bits as u16))
    }

    fn parse_id(value: &str) -> Result<u32> {
        value
            .parse()
            .ok()
            .filter(|id| *id != u32::MAX)
            .ok_or_else(|| Error::new(Errno::EINVAL))
    }

    fn owner(&self) -> (Uid, Gid) {
        let (uid, gid) = current_fs_ids();
        (self.uid.unwrap_or(uid), self.gid.unwrap_or(gid))
    }
}

pub(crate) mod cgroupfs;
pub(crate) mod configfs;
pub(crate) mod devpts;
pub mod devtmpfs;
pub(crate) mod overlayfs;
pub(crate) mod procfs;
pub(crate) mod pseudofs;
pub(crate) mod ramfs;
pub(crate) mod sysfs;
pub(crate) mod tmpfs;
pub(crate) mod virtiofs;

pub(super) fn init() {
    sysfs::init();
    procfs::init();
    cgroupfs::init();
    configfs::init();
    ramfs::init();
    tmpfs::init();
    devtmpfs::init();
    devpts::init();
    pseudofs::init();

    overlayfs::init();
    virtiofs::init();
}

pub(super) fn init_on_each_cpu() {
    procfs::init_on_each_cpu();
}

pub(super) fn init_in_first_kthread() {
    devtmpfs::init_in_first_kthread();
}
