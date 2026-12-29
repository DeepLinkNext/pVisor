//! Same-user subtree exclusion for independent stages targeting overlapping trees.
use super::{OverlayError, path_digest};
use std::{
    collections::BTreeMap,
    ffi::CString,
    fs::{self, File},
    io,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

pub(super) struct TargetApplyLock {
    // Closing these descriptors releases all locks, including on process death.
    _guards: Vec<File>,
}

impl TargetApplyLock {
    pub(super) fn acquire(target: &Path) -> Result<Self, OverlayError> {
        let directory = Self::open_directory(&Self::directory())?;
        let identity = Self::resolve(target)?;
        let mut guards = Vec::new();
        let mut inodes = BTreeMap::new();
        // Root-to-leaf intent locks let siblings proceed but exclude subtree replacement.
        for path in identity.ancestors().collect::<Vec<_>>().into_iter().rev() {
            let exclusive = path == identity;
            guards.push(Self::lock(path, &directory, exclusive)?);
            match fs::metadata(path) {
                Ok(meta) => {
                    inodes.insert((meta.dev(), meta.ino()), exclusive);
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        // Bind mounts can expose the same inode under unrelated canonical paths.
        for ((dev, ino), exclusive) in &inodes {
            let key = format!("inode-{dev}-{ino}");
            guards.push(Self::lock(Path::new(&key), &directory, *exclusive)?);
        }
        let current = fs::metadata(target);
        let unchanged = match current {
            Ok(meta) => inodes.get(&(meta.dev(), meta.ino())) == Some(&true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                !inodes.values().any(|exclusive| *exclusive)
            }
            Err(e) => return Err(e.into()),
        };
        if !unchanged || Self::resolve(target)? != identity {
            return Err(OverlayError::Apply(
                "target changed while waiting for apply lock".into(),
            ));
        }
        Ok(Self { _guards: guards })
    }

    fn resolve(target: &Path) -> io::Result<PathBuf> {
        match fs::canonicalize(target) {
            // Discard also works after removal of the original target.
            Err(e) if e.kind() == io::ErrorKind::NotFound => std::path::absolute(target),
            other => other,
        }
    }

    pub(super) fn directory() -> PathBuf {
        Path::new("/tmp").join(format!("pvisor-apply-locks-{}", unsafe { libc::geteuid() }))
    }

    #[cfg(test)]
    pub(super) fn acquire_in(target: &Path, directory: &Path) -> Result<File, OverlayError> {
        let path = target.canonicalize().unwrap_or_else(|_| target.to_owned());
        Self::lock(&path, &Self::open_directory(directory)?, true)
    }

    fn open_directory(directory: &Path) -> Result<File, OverlayError> {
        match fs::DirBuilder::new().mode(0o700).create(directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        let directory = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(directory)?;
        let metadata = directory.metadata()?;
        if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
            return Err(OverlayError::Apply(
                "apply lock directory must be private and owned by the current user".into(),
            ));
        }
        Ok(directory)
    }

    fn lock(identity: &Path, directory: &File, exclusive: bool) -> Result<File, OverlayError> {
        let name = CString::new(format!("{}.lock", path_digest(identity)))
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        use std::os::fd::{AsRawFd, FromRawFd};
        let fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDWR
                    | libc::O_CREAT
                    | libc::O_NOFOLLOW
                    | libc::O_NONBLOCK
                    | libc::O_CLOEXEC,
                0o600,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        let file = unsafe { File::from_raw_fd(fd) };
        let metadata = file.metadata()?;
        if !metadata.is_file()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o077 != 0
            || metadata.nlink() != 1
        {
            return Err(OverlayError::Apply(
                "apply lock must be a private, unaliased regular file".into(),
            ));
        }
        if exclusive {
            fs2::FileExt::lock_exclusive(&file)?;
        } else {
            fs2::FileExt::lock_shared(&file)?;
        }
        Ok(file)
    }
}
