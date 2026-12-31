// SPDX-License-Identifier: MPL-2.0

use crate::{
    fs::{
        file::{InodeMode, mkmod},
        fs_impls::{
            MountPermissions,
            ramfs::{self, RamFs},
        },
        pseudofs::AnonDeviceId,
        vfs::{
            file_system::{FileSystem, SuperBlock},
            inode::RevalidationPolicy,
            registry::{FsCreationCtx, FsType},
        },
    },
    prelude::*,
};

const TMPFS_MAGIC: u64 = 0x0102_1994;

/// Tmpfs shares RAM file storage, with a per-mount page limit.
pub(crate) type TmpFs = RamFs;

impl TmpFs {
    /// The internal memfd mount has no per-mount block limit.
    pub(in crate::fs) fn new_tmpfs() -> Arc<Self> {
        Self::with_block_limit("tmpfs", RevalidationPolicy::empty(), 0, None)
    }

    /// Creates a tmpfs-backed filesystem instance with a custom filesystem name
    /// and directory-entry revalidation policy.
    pub(in crate::fs) fn new_tmpfs_backing(
        name: &'static str,
        revalidation_policy: RevalidationPolicy,
    ) -> Arc<Self> {
        Self::with_block_limit(name, revalidation_policy, default_max_blocks(), None)
    }

    fn with_block_limit(
        name: &'static str,
        revalidation_policy: RevalidationPolicy,
        max_blocks: usize,
        permissions: Option<MountPermissions>,
    ) -> Arc<Self> {
        let anon_device_id = AnonDeviceId::acquire().expect("no device ID is available for tmpfs");
        let sb = {
            let mut super_block = SuperBlock::new(
                TMPFS_MAGIC,
                ramfs::BLOCK_SIZE,
                ramfs::NAME_MAX,
                anon_device_id.id(),
            );
            let max_inodes = default_max_inodes();
            super_block.blocks = max_blocks;
            super_block.bfree = max_blocks;
            super_block.bavail = max_blocks;
            super_block.files = max_inodes;
            super_block.ffree = max_inodes;
            super_block
        };
        Self::new_with_sb(name, anon_device_id, sb, revalidation_policy, permissions)
    }
}

fn default_max_blocks() -> usize {
    crate::vm::mem_total() / PAGE_SIZE / 2
}

fn mount_options(args: Option<&str>) -> Result<(usize, MountPermissions)> {
    let mut perms = MountPermissions::new(InodeMode::S_ISVTX | mkmod!(a + rwx));
    let mut blocks = default_max_blocks();
    for option in args.unwrap_or_default().split(',') {
        if perms.parse_option(option)? {
            continue;
        }
        if let Some(value) = option.strip_prefix("nr_blocks=") {
            blocks = value.parse().map_err(|_| Errno::EINVAL)?;
        } else if let Some(value) = option.strip_prefix("size=") {
            let (digits, unit) = value.split_at(
                value
                    .find(|c: char| !c.is_ascii_digit())
                    .unwrap_or(value.len()),
            );
            let n: usize = digits.parse().map_err(|_| Errno::EINVAL)?;
            let factor = match unit {
                "" => 1,
                "k" | "K" => 1 << 10,
                "m" | "M" => 1 << 20,
                "g" | "G" => 1 << 30,
                "t" | "T" => 1 << 40,
                "%" => {
                    blocks = (crate::vm::mem_total() / PAGE_SIZE)
                        .checked_mul(n)
                        .ok_or(Errno::EINVAL)?
                        / 100;
                    continue;
                }
                _ => return_errno!(Errno::EINVAL),
            };
            blocks = n
                .checked_mul(factor)
                .ok_or(Errno::EINVAL)?
                .div_ceil(PAGE_SIZE);
        }
    }
    Ok((blocks, perms))
}

fn default_max_inodes() -> usize {
    crate::vm::mem_total() / PAGE_SIZE / 2
}

pub(super) struct TmpFsType;

impl FsType for TmpFsType {
    type Key = ();

    fn name(&self) -> &'static str {
        "tmpfs"
    }

    fn create(&self, ctx: &FsCreationCtx) -> Result<Arc<dyn FileSystem>> {
        let (blocks, perms) = mount_options(ctx.args())?;
        Ok(TmpFs::with_block_limit(
            "tmpfs",
            RevalidationPolicy::empty(),
            blocks,
            Some(perms),
        ))
    }

    fn sysnode(&self) -> Option<Arc<dyn aster_systree::SysNode>> {
        None
    }
}
