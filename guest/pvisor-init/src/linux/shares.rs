//! Guest filesystem setup shared by Sessions and controlled workloads.
use super::{check, mount};
use pvisor_init::api::GuestConfig;
use std::{
    fs, io,
    os::unix::fs::{MetadataExt, PermissionsExt},
};

fn copy_volume(source: &std::path::Path, target: &std::path::Path, depth: usize) -> io::Result<()> {
    if depth > 256 {
        return Err(io::Error::other(
            "volume initialization exceeds directory depth limit",
        ));
    }
    let metadata = fs::symlink_metadata(source)?;
    if metadata.is_dir() {
        fs::create_dir_all(target)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_volume(&entry.path(), &target.join(entry.file_name()), depth + 1)?;
        }
    } else if metadata.is_file() {
        fs::copy(source, target)?;
    } else if metadata.file_type().is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(source)?, target)?;
    } else {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "volume initialization of special files is unsupported",
        ));
    }
    let path = std::ffi::CString::new(target.as_os_str().as_encoded_bytes())?;
    check(unsafe { libc::lchown(path.as_ptr(), metadata.uid(), metadata.gid()) })?;
    if !metadata.file_type().is_symlink() {
        fs::set_permissions(target, fs::Permissions::from_mode(metadata.mode()))?;
    }
    Ok(())
}

fn seed_volume(source: &std::path::Path, target: &std::path::Path) -> io::Result<()> {
    const MARKER: &str = ".pvisor-volume-initializing";
    let marker = target.join(MARKER);
    if fs::read_dir(target)?.next().transpose()?.is_some() {
        return match fs::symlink_metadata(marker) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
            Ok(_) => Err(io::Error::other(
                "incomplete volume initialization; inspect the volume before retrying",
            )),
        };
    }
    match fs::symlink_metadata(source.join(MARKER)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
        Ok(_) => {
            return Err(io::Error::other(
                "image contains reserved volume initialization marker",
            ));
        }
    }
    fs::File::create_new(&marker)?;
    // Another initializer may have completed since the empty-directory check.
    for entry in fs::read_dir(target)? {
        if entry?.file_name() != MARKER {
            return fs::remove_file(marker);
        }
    }
    copy_volume(source, target, 0)?;
    fs::remove_file(marker)
}

fn prepare_file_mountpoint(path: &std::path::Path) -> io::Result<()> {
    // Scratch images need not contain /run. Do not follow an image symlink
    // when preparing the internal staging directory.
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing file share parent"))?;
    match fs::create_dir(parent) {
        Ok(()) => {}
        Err(e)
            if e.kind() == io::ErrorKind::AlreadyExists
                && fs::symlink_metadata(parent)?.is_dir() => {}
        Err(e) => return Err(e),
    }
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            // Cold launches retain the container's writable upper, including
            // the empty directory beneath the previous virtio-fs mount.
            if !fs::symlink_metadata(path)?.is_dir()
                || fs::read_dir(path)?.next().transpose()?.is_some()
            {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "file share mountpoint must be an empty nonsymlink directory",
                ));
            }
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

fn writable_stage(target: &std::path::Path, barrier: &mut Option<fs::File>) -> io::Result<()> {
    use std::{
        os::unix::fs::{MetadataExt, fchown},
        path::Path,
    };
    let lower = Path::new("/.pvisor-lower");
    let wal = Path::new("/.pvisor-wal");
    // Session mountpoints can be nested. Never traverse an image symlink.
    let mut parent = std::path::PathBuf::from("/");
    for part in target
        .parent()
        .ok_or_else(|| io::Error::other("missing workspace parent"))?
        .components()
    {
        parent.push(part);
        if !fs::symlink_metadata(&parent)?.is_dir() {
            return Err(io::Error::other("invalid workspace ancestor"));
        }
    }
    for path in [target, lower, wal] {
        prepare_file_mountpoint(path)?;
    }
    super::mount_with_options(
        pvisor_init::api::STAGE_TAG,
        lower,
        "virtiofs",
        libc::MS_RDONLY,
        None,
    )?;
    super::mount_with_options("pvisor-wal-stage", wal, "virtiofs", 0, None)?;
    let root = fs::File::open(wal)?;
    root.sync_all()?;
    let attrs = fs::metadata(lower)?;
    let upper = fs::File::open(wal.join("upper"))?;
    let old = upper.metadata()?;
    if (old.uid(), old.gid()) != (attrs.uid(), attrs.gid()) {
        fchown(&upper, Some(attrs.uid()), Some(attrs.gid()))?;
    }
    if upper.metadata()?.mode() != attrs.mode() {
        upper.set_permissions(attrs.permissions())?;
    }
    super::mount_with_options(
        "overlay",
        target,
        "overlay",
        libc::MS_NOSUID | libc::MS_NODEV,
        Some(
            "lowerdir=/.pvisor-lower,upperdir=/.pvisor-wal/upper,workdir=/.pvisor-wal/work,userxattr",
        ),
    )?;
    // Mount probes create and remove temporary names. Do not expose their mtime.
    fs::File::open(target)?.set_modified(attrs.modified()?)?;
    // Only the merged view and PID 1's private sync descriptor survive.
    for name in [c"/.pvisor-lower", c"/.pvisor-wal"] {
        // SAFETY: each static C string is NUL-terminated and valid throughout umount2.
        check(unsafe { libc::umount2(name.as_ptr(), libc::MNT_DETACH) })?;
    }
    *barrier = Some(root);
    Ok(())
}

pub(super) fn install(config: &GuestConfig, barrier: &mut Option<fs::File>) -> io::Result<()> {
    let writable = config
        .mounts
        .iter()
        .any(|s| s.tag == pvisor_init::api::WRITABLE_STAGE_TAG);
    if writable != (std::env::var("PVISOR_STAGE_WAL").as_deref() == Ok("1"))
        || (writable && barrier.is_some())
    {
        return Err(io::Error::other("workspace WAL launch mismatch"));
    }
    // Seed from the image before any parent bind or volume hides a nested destination.
    for (index, share) in config
        .mounts
        .iter()
        .enumerate()
        .filter(|(_, s)| s.initialize)
    {
        fs::create_dir_all(&share.target)?;
        // devtmpfs is outside image destinations, including a volume at /run.
        let temporary = std::path::PathBuf::from(format!("/dev/pvisor-volume-{index}"));
        fs::create_dir(&temporary)?;
        super::mount_with_options(&share.tag, &temporary, "virtiofs", 0, None)?;
        seed_volume(&share.target, &temporary)?;
        let path = std::ffi::CString::new(temporary.as_os_str().as_encoded_bytes())?;
        // SAFETY: path owns the NUL-terminated mountpoint through the call.
        check(unsafe { libc::umount2(path.as_ptr(), 0) })?;
        fs::remove_dir(temporary)?;
    }
    for (index, share) in config.mounts.iter().enumerate() {
        if share.tag == pvisor_init::api::WRITABLE_STAGE_TAG {
            writable_stage(&share.target, barrier)?;
            continue;
        }
        if share.tag == pvisor_init::api::STAGE_TAG {
            prepare_file_mountpoint(&share.target)?;
            super::mount_with_options(
                &share.tag,
                &share.target,
                "virtiofs",
                libc::MS_RDONLY,
                None,
            )?;
            continue;
        }
        if share.source_file {
            let temporary = std::path::PathBuf::from(format!("/run/pvisor-file-{index}"));
            prepare_file_mountpoint(&temporary)?;
            mount(
                &share.tag,
                &temporary,
                "virtiofs",
                if share.read_only { libc::MS_RDONLY } else { 0 },
            )?;
            let source = temporary.join("file");
            if !fs::symlink_metadata(&source)?.is_file() {
                return Err(io::Error::other("file share entry is not an ordinary file"));
            }
            fs::create_dir_all(
                share
                    .target
                    .parent()
                    .ok_or_else(|| io::Error::other("file target has no parent"))?,
            )?;
            match fs::symlink_metadata(&share.target) {
                Ok(metadata) if metadata.is_file() => {}
                Ok(_) => return Err(io::Error::other("file bind target is not an ordinary file")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&share.target)?;
                }
                Err(error) => return Err(error),
            }
            mount(
                source
                    .to_str()
                    .ok_or_else(|| io::Error::other("invalid file share path"))?,
                &share.target,
                "none",
                libc::MS_BIND,
            )?;
            if share.read_only {
                mount(
                    "",
                    &share.target,
                    "none",
                    libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY,
                )?;
            }
            continue;
        }
        fs::create_dir_all(&share.target)?;
        mount(
            &share.tag,
            &share.target,
            "virtiofs",
            if share.read_only { libc::MS_RDONLY } else { 0 },
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    fn interrupted_volume_is_not_reused_or_erased() {
        let image = tempfile::tempdir().unwrap();
        let volume = tempfile::tempdir().unwrap();
        let socket = image.path().join("socket");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        assert!(seed_volume(image.path(), volume.path()).is_err());
        fs::remove_file(socket).unwrap();
        let data = volume.path().join("data");
        fs::write(&data, b"user").unwrap();
        assert!(seed_volume(image.path(), volume.path()).is_err());
        assert_eq!(fs::read(data).unwrap(), b"user");
    }

    #[test]
    fn file_mountpoint_creates_missing_run_but_refuses_a_link() {
        let root = tempfile::tempdir().unwrap();
        let run = root.path().join("run");
        prepare_file_mountpoint(&run.join("share")).unwrap();
        assert!(run.join("share").is_dir());
        let link = root.path().join("redirect");
        std::os::unix::fs::symlink(&run, &link).unwrap();
        assert!(prepare_file_mountpoint(&link.join("second")).is_err());
        assert!(!run.join("second").exists());
    }

    #[test]
    fn file_mountpoint_reuses_only_an_empty_nonsymlink_directory() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("mountpoint");
        prepare_file_mountpoint(&path).unwrap();
        let original = fs::symlink_metadata(&path).unwrap();
        prepare_file_mountpoint(&path).unwrap();
        assert_eq!(fs::symlink_metadata(&path).unwrap().ino(), original.ino());
        fs::write(path.join("keep"), b"image data").unwrap();
        assert!(prepare_file_mountpoint(&path).is_err());
        assert_eq!(fs::read(path.join("keep")).unwrap(), b"image data");
        let file = root.path().join("file");
        fs::write(&file, b"ordinary file").unwrap();
        assert!(prepare_file_mountpoint(&file).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"ordinary file");
        for target in [root.path().join("absent"), root.path().join("empty")] {
            if target.ends_with("empty") {
                fs::create_dir(&target).unwrap();
            }
            let link = root.path().join("link");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(prepare_file_mountpoint(&link).is_err());
            assert!(
                fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            fs::remove_file(link).unwrap();
        }
    }
}
