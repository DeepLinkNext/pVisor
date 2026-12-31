// SPDX-License-Identifier: MPL-2.0

use super::TidDirOps;
use crate::{
    fs::{
        file::mkmod,
        procfs::template::{ProcSym, ProcSymOps},
        vfs::{
            inode::{Inode, SymbolicLink},
            path::{Path, PathResolver},
        },
    },
    prelude::*,
    process::posix_thread::{AsPosixThread, alien_access::AlienAccessMode},
    thread::Thread,
};

pub(super) enum TaskPath {
    Cwd,
    Root,
    Exe,
}

impl TaskPath {
    pub(super) fn new_inode(self, dir: &TidDirOps, parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        ProcSym::new(TaskLink(dir.clone(), self), parent, mkmod!(a + rwx))
    }
}

struct TaskLink(TidDirOps, TaskPath);

impl ProcSymOps for TaskLink {
    fn owner_thread(&self) -> Option<Arc<Thread>> {
        self.0.thread()
    }

    fn read_link(&self) -> Result<SymbolicLink> {
        let Some((thread, process)) = self.0.thread_and_process() else {
            return_errno!(Errno::ENOENT);
        };
        let vmar_guard = process.lock_vmar();
        let target = thread.as_posix_thread().unwrap();
        target
            .check_alien_access_from(
                current_thread!().as_posix_thread().unwrap(),
                AlienAccessMode::READ_WITH_FS_CREDS,
            )
            .map_err(|_| Error::new(Errno::EACCES))?;
        let Some(vmar) = vmar_guard.as_ref() else {
            return_errno_with_message!(Errno::ENOENT, "the process has exited");
        };
        let select: fn(&PathResolver) -> &Path = match self.1 {
            TaskPath::Exe => {
                return Ok(SymbolicLink::Path(
                    vmar.process_vm().executable_path().clone(),
                ));
            }
            TaskPath::Cwd => PathResolver::cwd,
            TaskPath::Root => PathResolver::root,
        };
        let fs = target.read_fs().clone();
        drop(vmar_guard);
        // Path lookup may already hold a read guard on this thread's resolver.
        let resolver = fs.resolver().read_recursive();
        Ok(SymbolicLink::Path(select(&resolver).clone()))
    }
}
