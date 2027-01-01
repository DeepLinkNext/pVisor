//! Image ownership is independent of the permissions needed to populate the host tree.
use anyhow::Result;
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

#[cfg(target_os = "linux")]
pub(super) use linux::*;
#[cfg(not(target_os = "linux"))]
pub(super) use portable::*;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use anyhow::Context;
    use std::os::unix::fs::MetadataExt;

    pub(crate) const PRESERVE_PERMISSIONS: bool = false;

    pub(crate) fn directory_mode(mode: u32) -> u32 {
        (mode & 0o1777) | 0o500
    }

    // A layer need not contain headers for the root or intermediate directories.
    pub(crate) fn init_root(path: &Path) -> Result<()> {
        set_image_identity(path, 0, 0, 0o755)
    }

    pub(crate) fn create_ancestor(path: &Path) -> Result<bool> {
        fs::create_dir(path)?;
        init_root(path)?;
        Ok(true)
    }

    pub(crate) fn apply(path: &Path, header: &tar::Header) -> Result<()> {
        if header.entry_type().is_hard_link() || header.entry_type().is_symlink() {
            return Ok(());
        }
        set_image_identity(
            path,
            image_id(&header.as_old().uid, header.uid())?,
            image_id(&header.as_old().gid, header.gid())?,
            header.mode()?,
        )
    }

    fn image_id(field: &[u8], value: std::io::Result<u64>) -> Result<u32> {
        // Some tar producers leave numeric owner fields empty.
        if field.iter().all(|&b| b == 0 || b == b' ') {
            return Ok(0);
        }
        Ok(u32::try_from(value?)?)
    }

    pub(crate) fn set_image_identity(path: &Path, uid: u32, gid: u32, mode: u32) -> Result<()> {
        let metadata = fs::symlink_metadata(path)?;
        anyhow::ensure!(metadata.is_dir() || metadata.is_file(), "invalid OCI inode");
        let logical = (metadata.mode() & libc::S_IFMT) | (mode & 0o7777);
        // Keep backing readable for publication without installing image set-ID bits.
        let backing = (mode & 0o1777) | if metadata.is_dir() { 0o700 } else { 0o400 };
        fs::set_permissions(path, fs::Permissions::from_mode(backing | 0o200))
            .with_context(|| format!("make OCI import writable at {path:?}"))?;
        pvisor_overlay_core::sys::set_xattr(
            path,
            std::ffi::OsStr::new(pvisor_overlay_core::OVERRIDE_STAT_XATTR),
            format!("{uid}:{gid}:0{logical:o}").as_bytes(),
            0,
        )
        .with_context(|| {
            format!(
                "set OCI ownership xattr {} on {path:?}; check that the import filesystem and sandbox allow user xattr writes",
                pvisor_overlay_core::OVERRIDE_STAT_XATTR
            )
        })?;
        if backing & 0o200 == 0 {
            fs::set_permissions(path, fs::Permissions::from_mode(backing))
                .with_context(|| format!("restore OCI import permissions at {path:?}"))?;
        }
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
mod portable {
    use super::*;

    pub(crate) const PRESERVE_PERMISSIONS: bool = true;

    pub(crate) fn directory_mode(mode: u32) -> u32 {
        mode
    }

    pub(crate) fn init_root(_: &Path) -> Result<()> {
        Ok(())
    }

    pub(crate) fn create_ancestor(_: &Path) -> Result<bool> {
        // tar creates missing parents while unpacking.
        Ok(false)
    }

    pub(crate) fn apply(path: &Path, header: &tar::Header) -> Result<()> {
        #[cfg(target_os = "macos")]
        set_image_identity(path, header)?;
        if header.entry_type().is_dir() {
            fs::set_permissions(path, fs::Permissions::from_mode(header.mode()? | 0o700))?;
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn set_image_identity(path: &Path, header: &tar::Header) -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::symlink_metadata(path)?;
        let mode = metadata.mode();
        let temporarily_writable = !metadata.file_type().is_symlink() && mode & 0o200 == 0;
        if temporarily_writable {
            fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o200))?;
        }
        let override_stat = format!(
            "{}:{}:0{mode:o}",
            header.uid().unwrap_or(0),
            header.gid().unwrap_or(0)
        );
        let xattr_result = pvisor_overlay_core::sys::set_xattr(
            path,
            std::ffi::OsStr::new("user.containers.override_stat"),
            override_stat.as_bytes(),
            0,
        );
        if temporarily_writable {
            fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
        }
        xattr_result?;
        Ok(())
    }
}
