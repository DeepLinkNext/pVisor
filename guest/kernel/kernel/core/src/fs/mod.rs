// SPDX-License-Identifier: MPL-2.0

pub mod file;
mod fs_impls;
pub(crate) mod pipe;
pub(crate) mod rootfs;
pub(crate) mod thread_info;
pub mod utils;
pub mod vfs;

pub use fs_impls::devtmpfs;
pub(crate) use fs_impls::virtiofs::reclaim_for_fault;
#[cfg(target_arch = "x86_64")]
pub(crate) use fs_impls::virtiofs::{FORK_SEED_OFFSET, ROOT_MASK_OFFSET};
pub(crate) use fs_impls::{cgroupfs, configfs, devpts, procfs, pseudofs, ramfs, sysfs, tmpfs};

use crate::{
    fs::{
        file::{AccessMode, InodeType, OpenArgs, file_table::FdFlags, mkmod},
        vfs::{
            path::{FsPath, Path, PathResolver, PerMountFlags},
            registry::FsAndRoot,
        },
    },
    prelude::*,
};

pub(crate) fn init() {
    vfs::init();
    fs_impls::init();
}

pub(crate) fn init_on_each_cpu() {
    fs_impls::init_on_each_cpu();
}

pub(crate) fn init_in_first_kthread() {
    fs_impls::init_in_first_kthread();
}

pub(crate) fn init_in_first_process(ctx: &Context) {
    let fs = ctx.thread_local.borrow_fs();
    let dev = lookup_or_create_dev(&fs.resolver().read()).unwrap();
    dev.mount(
        FsAndRoot::new(devtmpfs::singleton().clone()),
        PerMountFlags::default(),
        Some("devtmpfs".to_string()),
        ctx,
    )
    .unwrap();

    // Initialize the file table for the first process.
    let path_resolver = fs.resolver().read();
    let tty_path = FsPath::try_from("/dev/console").unwrap();
    let stdin = {
        let open_args = OpenArgs::from_modes(AccessMode::O_RDONLY, mkmod!(u+r));
        path_resolver
            .lookup(&tty_path)
            .unwrap()
            .open(open_args)
            .unwrap()
    };
    let stdout = {
        let open_args = OpenArgs::from_modes(AccessMode::O_WRONLY, mkmod!(u+w));
        path_resolver
            .lookup(&tty_path)
            .unwrap()
            .open(open_args)
            .unwrap()
    };
    let stderr = {
        let open_args = OpenArgs::from_modes(AccessMode::O_WRONLY, mkmod!(u+w));
        path_resolver
            .lookup(&tty_path)
            .unwrap()
            .open(open_args)
            .unwrap()
    };

    let mut file_table_ref = ctx.thread_local.borrow_file_table_mut();
    let mut file_table = file_table_ref.unwrap().write();

    let limit = ctx.process.nofile_limit();
    file_table.insert(Arc::new(stdin), FdFlags::empty(), limit).unwrap();
    file_table.insert(Arc::new(stdout), FdFlags::empty(), limit).unwrap();
    file_table.insert(Arc::new(stderr), FdFlags::empty(), limit).unwrap();
}

fn lookup_or_create_dev(path_resolver: &PathResolver) -> Result<Path> {
    match path_resolver.lookup(&FsPath::try_from("/dev")?) {
        Err(error) if error.error() == Errno::ENOENT => {
            path_resolver
                .root()
                .new_child("dev", InodeType::Dir, mkmod!(a+rx, u+w))
        }
        result => result,
    }
}
