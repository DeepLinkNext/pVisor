mod augment_fs;
#[cfg(target_os = "linux")]
mod dax;
mod device;
#[allow(dead_code)]
mod filesystem;
pub mod fuse;
mod guest_exit;
mod guest_index;
mod inode_alloc;
#[allow(dead_code)]
mod multikey;
mod null_fs;
mod overlay;
mod read_only;
mod server;
pub mod snapshot;
pub mod virtual_entry;
mod wire;
mod worker;
pub(crate) mod write_buffer;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
pub use linux::fs_utils;
#[cfg(target_os = "linux")]
pub use linux::passthrough;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "macos")]
pub use macos::fs_utils;
#[cfg(target_os = "macos")]
pub use macos::passthrough;

use super::bindings;
use super::descriptor_utils;

pub use self::defs::uapi::VIRTIO_ID_FS as TYPE_FS;
pub use self::device::Fs;
pub use self::filesystem::ExportTable;
pub use self::overlay::Config as OverlayConfig;
pub use self::wire::FsError;
use self::wire::Result;

#[cfg(all(target_os = "linux", not(any(feature = "tee", feature = "aws-nitro"))))]
pub(crate) fn record_wal_special(
    upper: &std::path::Path,
    path: &std::path::Path,
    owner: (u32, u32),
    mode: u16,
) -> std::io::Result<()> {
    let (file, attr) = wal_special_stat(path)?;
    let catalog = linux::inode_metadata::Catalog::new(upper, c".wh..pvisor-socket-metadata")?;
    catalog.update(&file, attr, |stored| {
        stored.st_uid = owner.0;
        stored.st_gid = owner.1;
        stored.st_mode = (stored.st_mode & libc::S_IFMT) | u32::from(mode & 0o777);
        Ok(())
    })?;
    Ok(())
}

#[cfg(all(target_os = "linux", not(any(feature = "tee", feature = "aws-nitro"))))]
fn wal_special_stat(path: &std::path::Path) -> std::io::Result<(std::fs::File, libc::stat64)> {
    use std::os::fd::AsRawFd;
    let file = snapshot::pin_inode(path)?;
    let mut attr = std::mem::MaybeUninit::<libc::stat64>::uninit();
    // SAFETY: file pins the inode itself and fstat initializes attr on success.
    if unsafe { libc::fstat64(file.as_raw_fd(), attr.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: fstat64 succeeded above.
    Ok((file, unsafe { attr.assume_init() }))
}

#[cfg(all(target_os = "linux", not(any(feature = "tee", feature = "aws-nitro"))))]
pub(crate) fn wal_special_attrs(
    upper: &std::path::Path,
    path: &std::path::Path,
) -> std::io::Result<(u32, u32, u16)> {
    let (file, attr) = wal_special_stat(path)?;
    let catalog = linux::inode_metadata::Catalog::new(upper, c".wh..pvisor-socket-metadata")?;
    let stored = catalog.attributes(&file, attr)?.ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "missing WAL inode metadata",
        )
    })?;
    Ok((
        stored.st_uid,
        stored.st_gid,
        (stored.st_mode & 0o777) as u16,
    ))
}

mod defs {
    pub const FS_DEV_ID: &str = "virtio_fs";
    pub const QUEUE_SIZE: u16 = 1024;
    // High priority queue.
    pub const HPQ_INDEX: usize = 0;
    // Request queue.
    pub const REQ_INDEX: usize = 1;

    pub mod uapi {
        pub const VIRTIO_ID_FS: u32 = 26;
    }
}

use std::io;

type FsPid = libc::pid_t;
const UNKNOWN_IOCTL: i32 = libc::ENOTTY;

fn setattr_mode(arg: &fuse::SetattrIn) -> io::Result<libc::mode_t> {
    if arg.valid & fuse::SetattrValid::MODE.bits() == 0 {
        return Ok(0);
    }
    // All Unix hosts enforce the same range as macOS's 16-bit mode_t.
    u16::try_from(arg.mode)
        .map(libc::mode_t::from)
        .map_err(|_| fs_utils::einval())
}
