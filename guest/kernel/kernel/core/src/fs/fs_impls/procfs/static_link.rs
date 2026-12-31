// SPDX-License-Identifier: MPL-2.0

use crate::{
    fs::{
        file::mkmod,
        procfs::template::{ProcSym, ProcSymOps},
        vfs::inode::{Inode, SymbolicLink},
    },
    prelude::*,
};

pub(super) struct StaticLink(&'static str);

impl StaticLink {
    pub(super) fn new_inode(target: &'static str, parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        ProcSym::new(Self(target), parent, mkmod!(a+rwx))
    }
}

impl ProcSymOps for StaticLink {
    fn link_size(&self) -> usize {
        self.0.len()
    }

    fn read_link(&self) -> Result<SymbolicLink> {
        Ok(SymbolicLink::Plain(self.0.to_string()))
    }
}
