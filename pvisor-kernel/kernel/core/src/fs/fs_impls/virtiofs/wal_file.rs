// SPDX-License-Identifier: MPL-2.0

use core::time::Duration;

use super::fs::VirtioFs;
use crate::{
    fs::{
        file::{InodeMode, InodeType, MappableObject, StatusFlags, SyncMode},
        vfs::{
            file_system::FileSystem,
            inode::{Extension, FileOps, Inode, Metadata},
            path::Dentry,
        },
    },
    prelude::*,
    process::{Gid, Uid},
    vm::vmar::FileMmapRequest,
};

pub(super) const LOCAL_INO: u64 = 1 << 63;

pub(super) struct WalFile {
    fs: Weak<VirtioFs>,
    object: u64,
    extension: Extension,
}

impl WalFile {
    pub(super) fn new(fs: &Arc<VirtioFs>, object: u64) -> Self {
        Self {
            fs: Arc::downgrade(fs),
            object,
            extension: Extension::new(),
        }
    }

    fn fs_ref(&self) -> Arc<VirtioFs> {
        self.fs.upgrade().unwrap()
    }
}

impl FileOps for WalFile {
    fn read_at(&self, offset: usize, writer: &mut VmWriter, flags: StatusFlags) -> Result<usize> {
        if flags.contains(StatusFlags::O_DIRECT) {
            return_errno!(Errno::EOPNOTSUPP);
        }
        self.fs_ref()
            .wal_stage()
            .unwrap()
            .lock()
            .read(self.object, offset, writer)
    }

    fn write_at(&self, offset: usize, reader: &mut VmReader, flags: StatusFlags) -> Result<usize> {
        if flags.intersects(StatusFlags::O_DIRECT | StatusFlags::O_SYNC | StatusFlags::O_DSYNC) {
            return_errno!(Errno::EOPNOTSUPP);
        }
        self.fs_ref().wal_stage().unwrap().lock().write(
            self.object,
            offset,
            flags.contains(StatusFlags::O_APPEND),
            reader,
        )
    }
}

impl Inode for WalFile {
    fn size(&self) -> usize {
        self.metadata().unwrap().size
    }

    fn resize(&self, _dentry: &Dentry, size: usize) -> Result<()> {
        self.fs_ref()
            .wal_stage()
            .unwrap()
            .lock()
            .resize(self.object, size)
    }

    fn metadata(&self) -> Result<Metadata> {
        self.fs_ref()
            .wal_stage()
            .unwrap()
            .lock()
            .metadata(self.ino())
    }

    fn ino(&self) -> u64 {
        LOCAL_INO | self.object
    }

    fn type_(&self) -> InodeType {
        InodeType::File
    }

    fn mode(&self) -> Result<InodeMode> {
        Ok(self.metadata()?.mode)
    }

    fn set_mode(&self, _dentry: &Dentry, _mode: InodeMode) -> Result<()> {
        return_errno!(Errno::EOPNOTSUPP);
    }

    fn owner(&self) -> Result<Uid> {
        Ok(self.metadata()?.uid)
    }

    fn set_owner(&self, _dentry: &Dentry, _uid: Uid) -> Result<()> {
        return_errno!(Errno::EOPNOTSUPP);
    }

    fn group(&self) -> Result<Gid> {
        Ok(self.metadata()?.gid)
    }

    fn set_group(&self, _dentry: &Dentry, _gid: Gid) -> Result<()> {
        return_errno!(Errno::EOPNOTSUPP);
    }

    fn atime(&self) -> Duration {
        self.metadata().unwrap().last_access_at
    }

    fn set_atime(&self, _dentry: &Dentry, _time: Duration) {}

    fn mtime(&self) -> Duration {
        self.metadata().unwrap().last_modify_at
    }

    fn set_mtime(&self, _dentry: &Dentry, _time: Duration) {}

    fn ctime(&self) -> Duration {
        self.metadata().unwrap().last_meta_change_at
    }

    fn set_ctime(&self, _dentry: &Dentry, _time: Duration) {}

    fn sync(&self, _mode: SyncMode) -> Result<()> {
        return_errno!(Errno::EOPNOTSUPP);
    }

    fn mappable(&self, request: FileMmapRequest) -> Result<MappableObject<'_>> {
        if request.is_shared() {
            return_errno!(Errno::ENODEV);
        }
        let fs = self.fs_ref();
        let snapshot = fs.wal_stage().unwrap().lock().snapshot(self.object)?;
        Ok(MappableObject::ImmutableFile(snapshot))
    }

    fn fs(&self) -> Arc<dyn FileSystem> {
        self.fs_ref()
    }

    fn extension(&self) -> &Extension {
        &self.extension
    }
}
