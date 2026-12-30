mod device;
pub mod dyn_filesystem;
#[allow(dead_code)]
#[path = "../../../../devices/virtio/fs/filesystem.rs"]
pub mod filesystem;
#[path = "../../../../devices/virtio/fs/fuse.rs"]
pub mod fuse;
mod server;
#[path = "../../../../devices/virtio/fs/wire.rs"]
mod wire;
mod worker;

pub mod windows;
pub use windows::fs_utils;
pub use windows::passthrough;

use super::bindings;
use super::descriptor_utils;

pub use self::defs::uapi::VIRTIO_ID_FS as TYPE_FS;
pub use self::device::Fs;
pub use self::dyn_filesystem::{DynFileSystem, DynFileSystemAdapter};
pub use self::filesystem::ExportTable;
pub use self::wire::FsError;
use self::wire::Result;

mod defs {
    use super::super::QueueConfig;

    pub const FS_DEV_ID: &str = "virtio_fs";
    pub const NUM_QUEUES: usize = 2;
    pub const QUEUE_SIZE: u16 = 1024;
    pub static QUEUE_CONFIG: [QueueConfig; NUM_QUEUES] = [QueueConfig::new(QUEUE_SIZE); NUM_QUEUES];
    // High priority queue.
    pub const HPQ_INDEX: usize = 0;
    // Request queue.
    pub const REQ_INDEX: usize = 1;

    pub mod uapi {
        pub const VIRTIO_ID_FS: u32 = 26;
    }
}

use std::io;

type FsPid = u32;
const UNKNOWN_IOCTL: i32 = bindings::LINUX_ENOSYS;

fn setattr_mode(arg: &fuse::SetattrIn) -> io::Result<u32> {
    // Synthetic stat retains all 32 bits; passthrough checks the MODE selector.
    Ok(arg.mode)
}

#[path = "../../../../devices/virtio/fs/guest_exit.rs"]
mod guest_exit;
