// SPDX-License-Identifier: MPL-2.0

use core::time::Duration;

use super::{
    fs::VirtioFs,
    wal_stage::{DetachedInodes, WalPages},
};
use crate::fs::vfs::xattr::{XattrName, XattrSetFlags};
use crate::{
    fs::{
        file::{
            AccessMode, InodeMode, InodeType, MappableObject, PerOpenFileOps, StatusFlags, SyncMode,
        },
        pipe::Pipe,
        utils::DirentVisitor,
        vfs::{
            file_system::FileSystem,
            inode::{Extension, FileOps, Inode, Metadata, MknodType, RenameMode, SymbolicLink},
            path::Dentry,
        },
    },
    prelude::*,
    process::{Gid, Uid},
    vm::{page_cache::Vmo, vmar::FileMmapRequest},
};

pub(super) const LOCAL_INO: u64 = 1 << 63;

pub(super) enum WalNode {
    Whiteout,
    Directory,
    File(Mutex<WalPages>),
    Socket,
    Fifo(Pipe),
    Symlink(String),
}

pub(super) struct WalInode {
    fs: Weak<VirtioFs>,
    object: u64,
    node: WalNode,
    extension: Extension,
    detached: Weak<DetachedInodes>,
}

/// Initialize a fresh, unpublished workdir copy from its lower inode.
/// The thread flushing an authorized timestamp need not own the file.
pub(in crate::fs::fs_impls) fn stage_copy_up_attributes(
    temp: &dyn Inode,
    lower: &dyn Inode,
) -> Result<()> {
    let inode = temp.downcast_ref::<WalInode>().ok_or(Errno::EINVAL)?;
    let attrs = lower.metadata()?;
    let fs = inode.fs_ref();
    fs.wal_stage()
        .unwrap()
        .lock()
        .stage_copy_up_attributes(inode.ino(), attrs)
}

impl WalInode {
    pub(super) fn new(
        fs: &Arc<VirtioFs>,
        object: u64,
        node: WalNode,
        detached: Weak<DetachedInodes>,
    ) -> Self {
        Self {
            fs: Arc::downgrade(fs),
            object,
            node,
            extension: Extension::new(),
            detached,
        }
    }

    fn pages(&self) -> Result<&Mutex<WalPages>> {
        match &self.node {
            WalNode::File(pages) => Ok(pages),
            WalNode::Directory => Err(Error::new(Errno::EISDIR)),
            WalNode::Whiteout | WalNode::Socket | WalNode::Fifo(_) => Err(Error::new(Errno::ENXIO)),
            WalNode::Symlink(_) => Err(Error::new(Errno::EINVAL)),
        }
    }

    pub(super) fn fs_ref(&self) -> Arc<VirtioFs> {
        self.fs.upgrade().unwrap()
    }
}

impl Drop for WalInode {
    fn drop(&mut self) {
        // Unlink can release the final reference while holding the stage lock.
        if let Some(detached) = self.detached.upgrade() {
            detached.lock().remove(&self.ino());
        }
    }
}

impl FileOps for WalInode {
    fn read_at(&self, offset: usize, writer: &mut VmWriter, flags: StatusFlags) -> Result<usize> {
        if flags.contains(StatusFlags::O_DIRECT) {
            return_errno!(Errno::EOPNOTSUPP);
        }
        let fs = self.fs_ref();
        let pages = self.pages()?.lock();
        let size = fs.wal_stage().unwrap().lock().metadata(self.ino())?.size;
        pages.read(size, offset, writer)
    }

    fn write_at(&self, offset: usize, reader: &mut VmReader, flags: StatusFlags) -> Result<usize> {
        if flags.contains(StatusFlags::O_DIRECT) {
            return_errno!(Errno::EOPNOTSUPP);
        }
        let fs = self.fs_ref();
        fs.write_wal(
            (self.ino(), self.object),
            self.pages()?,
            offset,
            reader,
            flags,
        )
    }
    fn readdir_at(&self, offset: usize, visitor: &mut dyn DirentVisitor) -> Result<usize> {
        self.fs_ref()
            .wal_stage()
            .unwrap()
            .lock()
            .readdir(self.ino(), offset, visitor)
    }
}

impl Inode for WalInode {
    fn size(&self) -> usize {
        self.metadata().unwrap().size
    }

    fn resize(&self, _dentry: &Dentry, size: usize) -> Result<()> {
        let mut pages = self.pages()?.lock();
        self.fs_ref()
            .wal_stage()
            .unwrap()
            .lock()
            .resize(self.ino(), self.object, &mut pages, size)
    }

    fn get_xattr(&self, name: XattrName, out: &mut VmWriter) -> Result<usize> {
        let fs = self.fs_ref();
        let stage = fs.wal_stage().ok_or(Errno::EOPNOTSUPP)?;
        if self.type_() != InodeType::Dir {
            return_errno!(Errno::EOPNOTSUPP);
        }
        stage
            .lock()
            .get_dir_xattr(self.ino(), name.full_name(), out)
    }
    fn list_xattr(
        &self,
        name: crate::fs::vfs::xattr::XattrNamespace,
        out: &mut VmWriter,
    ) -> Result<usize> {
        let fs = self.fs_ref();
        let stage = fs.wal_stage().ok_or(Errno::EOPNOTSUPP)?;
        if self.type_() != InodeType::Dir {
            return_errno!(Errno::EOPNOTSUPP);
        }
        stage.lock().list_dir_xattr(self.ino(), name, out)
    }
    fn set_xattr(
        &self,
        _: &Dentry,
        name: XattrName,
        input: &mut VmReader,
        flags: XattrSetFlags,
    ) -> Result<()> {
        let fs = self.fs_ref();
        let stage = fs.wal_stage().ok_or(Errno::EOPNOTSUPP)?;
        if self.type_() != InodeType::Dir {
            return_errno!(Errno::EOPNOTSUPP);
        }
        stage
            .lock()
            .set_dir_xattr(self.ino(), name.full_name(), Some(input), flags)
    }
    fn remove_xattr(&self, _: &Dentry, name: XattrName) -> Result<()> {
        let fs = self.fs_ref();
        let stage = fs.wal_stage().ok_or(Errno::EOPNOTSUPP)?;
        if self.type_() != InodeType::Dir {
            return_errno!(Errno::EOPNOTSUPP);
        }
        stage.lock().set_dir_xattr(
            self.ino(),
            name.full_name(),
            None,
            XattrSetFlags::REPLACE_ONLY,
        )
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
        match self.node {
            WalNode::Whiteout => InodeType::CharDevice,
            WalNode::Directory => InodeType::Dir,
            WalNode::File(_) => InodeType::File,
            WalNode::Socket => InodeType::Socket,
            WalNode::Fifo(_) => InodeType::NamedPipe,
            WalNode::Symlink(_) => InodeType::SymLink,
        }
    }

    fn mode(&self) -> Result<InodeMode> {
        Ok(self.metadata()?.mode)
    }

    fn set_mode(&self, _dentry: &Dentry, mode: InodeMode) -> Result<()> {
        self.fs_ref()
            .wal_stage()
            .unwrap()
            .lock()
            .chmod(self.ino(), mode)
    }

    fn set_ownership(&self, _: &Dentry, uid: Option<Uid>, gid: Option<Gid>) -> Result<()> {
        self.fs_ref()
            .wal_stage()
            .unwrap()
            .lock()
            .chown(self.ino(), uid, gid)
    }

    fn owner(&self) -> Result<Uid> {
        Ok(self.metadata()?.uid)
    }

    fn set_owner(&self, dentry: &Dentry, uid: Uid) -> Result<()> {
        self.set_ownership(dentry, Some(uid), None)
    }

    fn group(&self) -> Result<Gid> {
        Ok(self.metadata()?.gid)
    }

    fn set_group(&self, dentry: &Dentry, gid: Gid) -> Result<()> {
        self.set_ownership(dentry, None, Some(gid))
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

    fn set_times(
        &self,
        _: &Dentry,
        atime: Option<Duration>,
        mtime: Option<Duration>,
        ctime: Duration,
    ) -> Result<()> {
        self.fs_ref()
            .wal_stage()
            .unwrap()
            .lock()
            .set_times(self.ino(), atime, mtime, ctime)
    }

    fn lookup(&self, name: &str) -> Result<Arc<dyn Inode>> {
        self.fs_ref()
            .wal_stage()
            .unwrap()
            .lock()
            .lookup(self.ino(), name)
    }

    fn create(
        &self,
        _: &Dentry,
        name: &str,
        kind: InodeType,
        mode: InodeMode,
    ) -> Result<Arc<dyn Inode>> {
        let fs = self.fs_ref();
        fs.wal_stage()
            .unwrap()
            .lock()
            .create(&fs, self.ino(), name, kind, mode)
    }

    fn create_symlink(
        &self,
        _: &Dentry,
        name: &str,
        target: &str,
        mode: InodeMode,
    ) -> Result<Arc<dyn Inode>> {
        let fs = self.fs_ref();
        fs.wal_stage().unwrap().lock().create_node(
            &fs,
            self.ino(),
            name,
            mode,
            WalNode::Symlink(target.into()),
        )
    }

    fn open(
        &self,
        _: &Dentry,
        access: AccessMode,
        flags: StatusFlags,
    ) -> Option<Result<Box<dyn PerOpenFileOps>>> {
        match &self.node {
            WalNode::Fifo(pipe) => Some(pipe.open_named(access, flags)),
            _ => None,
        }
    }

    fn mknod(
        &self,
        _: &Dentry,
        name: &str,
        mode: InodeMode,
        kind: MknodType,
    ) -> Result<Arc<dyn Inode>> {
        if !matches!(self.node, WalNode::Directory) {
            return_errno!(Errno::ENOTDIR);
        }
        let node = match kind {
            MknodType::CharDevice(0) if mode.is_empty() => WalNode::Whiteout,
            MknodType::NamedPipe if mode.bits() & !0o777 == 0 => WalNode::Fifo(Pipe::new()),
            _ => return_errno!(Errno::EOPNOTSUPP),
        };
        let fs = self.fs_ref();
        fs.wal_stage()
            .unwrap()
            .lock()
            .create_node(&fs, self.ino(), name, mode, node)
    }

    fn read_link(&self) -> Result<SymbolicLink> {
        match &self.node {
            WalNode::Symlink(target) => Ok(SymbolicLink::Plain(target.clone())),
            _ => Err(Error::new(Errno::EINVAL)),
        }
    }

    fn link(&self, _: &Dentry, old: &Dentry, name: &str) -> Result<()> {
        self.fs_ref()
            .wal_stage()
            .unwrap()
            .lock()
            .link(self.ino(), name, old.inode())
    }

    fn unlink(&self, child: &Dentry) -> Result<()> {
        self.fs_ref()
            .wal_stage()
            .unwrap()
            .lock()
            .unlink(self.ino(), &child.name())
    }

    fn rmdir(&self, child: &Dentry) -> Result<()> {
        self.fs_ref()
            .wal_stage()
            .unwrap()
            .lock()
            .rmdir(self.ino(), &child.name())
    }

    fn rename(
        &self,
        child: &Dentry,
        dest: &Dentry,
        name: &str,
        _: Option<&Arc<dyn Inode>>,
        mode: RenameMode,
    ) -> Result<()> {
        let fs = self.fs_ref();
        fs.wal_stage()
            .unwrap()
            .lock()
            .rename_to(&fs, self.ino(), &child.name(), dest, name, mode)
    }

    fn sync(&self, _mode: SyncMode) -> Result<()> {
        self.fs_ref().sync_wal()
    }

    fn mappable(&self, request: FileMmapRequest) -> Result<MappableObject<'_>> {
        if request.is_shared() {
            return_errno!(Errno::ENODEV);
        }
        Ok(MappableObject::PrivateFile(self.pages()?.lock().vmo()))
    }

    fn page_cache(&self) -> Option<Arc<Vmo>> {
        self.pages().ok().map(|pages| pages.lock().vmo())
    }

    fn advise_dontneed(&self, range: core::ops::Range<usize>) {
        let Ok(pages) = self.pages() else { return };
        let pages = pages.lock();
        let size = self.size();
        let end = if range.end >= size {
            size.div_ceil(PAGE_SIZE)
        } else {
            range.end / PAGE_SIZE
        };
        pages
            .vmo()
            .advise_dontneed(range.start.div_ceil(PAGE_SIZE)..end);
    }

    fn fs(&self) -> Arc<dyn FileSystem> {
        self.fs_ref()
    }

    fn extension(&self) -> &Extension {
        &self.extension
    }
}
