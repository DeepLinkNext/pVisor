//! Streaming copies through guest control or a fenced stopped OverlayCore.
use super::*;
use pvisor_init::api::{FileRequest, StdinFrame};
use pvisor_overlay_core::{OverlayCore, backend, service::FilesystemService, sys};
use std::ffi::{CString, OsStr, OsString};
use std::os::{
    fd::{AsRawFd, FromRawFd},
    unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{FileExt, PermissionsExt},
    },
};

struct Entry {
    directory: bool,
    mode: u32,
}
trait Tree {
    fn stat(&self, path: &Path) -> anyhow::Result<Option<Entry>>;
    fn names(&self, path: &Path) -> anyhow::Result<Vec<OsString>>;
    fn read(&self, path: &Path, output: &mut File) -> anyhow::Result<()>;
    fn write(&self, path: &Path, input: &mut File, mode: u32) -> anyhow::Result<()>;
    fn mkdir(&self, path: &Path) -> anyhow::Result<()>;
    fn chmod(&self, path: &Path, mode: u32) -> anyhow::Result<()>;
}

fn normal(path: &Path) -> anyhow::Result<PathBuf> {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(name) => result.push(name),
            std::path::Component::RootDir | std::path::Component::CurDir => {}
            _ => bail!("cp paths cannot contain '..'"),
        }
    }
    Ok(result)
}

fn entry(metadata: fs::Metadata) -> anyhow::Result<Entry> {
    ensure!(
        metadata.is_dir() || metadata.is_file(),
        "cp supports ordinary files/directories, not symlinks or special files"
    );
    Ok(Entry {
        directory: metadata.is_dir(),
        mode: metadata.mode() & 0o777,
    })
}

// Caller-selected host parent is canonicalized once, then pinned. All subsequent
// traversal uses openat/O_NOFOLLOW; guest-supplied names never become authority
// to follow a host link or truncate a FIFO/device.
struct Host {
    root: File,
}

/// Descriptor-relative access for one Compose watch scan. Paths supplied by
/// the scanner stay relative to the pinned project directory.
pub(super) struct WatchRoot(Host);

impl WatchRoot {
    pub(super) fn new(base: &Path) -> io::Result<Self> {
        let root = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(base)?;
        Ok(Self(Host { root }))
    }

    pub(super) fn open(&self, path: &Path) -> io::Result<File> {
        self.0.open(path, libc::O_RDONLY)
    }

    pub(super) fn names(&self, path: &Path) -> anyhow::Result<Vec<OsString>> {
        self.0.names(path)
    }
}

impl Host {
    fn endpoint(path: &Path) -> anyhow::Result<(Self, PathBuf)> {
        let absolute = if path.is_absolute() {
            path.to_owned()
        } else {
            std::env::current_dir()?.join(path)
        };
        // The caller explicitly selects this host parent. Resolve it using host
        // semantics (including ../ and symlink/../), then pin its descriptor.
        // Only recursively received entry names are restricted to no-follow
        // relative components; do not apply guest traversal rules to host argv.
        let absolute =
            if absolute.file_name().is_none() || absolute.as_os_str().as_bytes().ends_with(b"/.") {
                absolute.canonicalize()?
            } else {
                absolute
            };
        let name = absolute
            .file_name()
            .context("host copy endpoint needs a basename")?;
        let parent = absolute
            .parent()
            .context("host endpoint has no parent")?
            .canonicalize()?;
        let root = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(parent)?;
        Ok((Self { root }, name.into()))
    }
    fn open(&self, path: &Path, flags: i32) -> io::Result<File> {
        let mut directory = self.root.try_clone()?;
        let components: Vec<_> = path.components().collect();
        for (index, component) in components.iter().enumerate() {
            let std::path::Component::Normal(name) = component else {
                return Err(io::Error::from_raw_os_error(libc::EINVAL));
            };
            let name = CString::new(name.as_bytes())?;
            let flags = if index + 1 == components.len() {
                flags
            } else {
                libc::O_RDONLY | libc::O_DIRECTORY
            };
            let fd = unsafe {
                libc::openat(
                    directory.as_raw_fd(),
                    name.as_ptr(),
                    flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
                    0o600,
                )
            };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            directory = unsafe { File::from_raw_fd(fd) };
        }
        Ok(directory)
    }
}

impl Tree for Host {
    fn stat(&self, path: &Path) -> anyhow::Result<Option<Entry>> {
        match self.open(path, libc::O_RDONLY) {
            Ok(file) => Ok(Some(entry(file.metadata()?)?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
    fn names(&self, path: &Path) -> anyhow::Result<Vec<OsString>> {
        let directory = self.open(path, libc::O_RDONLY | libc::O_DIRECTORY)?;
        let fd = unsafe { libc::dup(directory.as_raw_fd()) };
        ensure!(fd >= 0, "{}", io::Error::last_os_error());
        let dir = unsafe { libc::fdopendir(fd) };
        if dir.is_null() {
            unsafe {
                libc::close(fd);
            }
            return Err(io::Error::last_os_error().into());
        }
        struct Guard(*mut libc::DIR);
        impl Drop for Guard {
            fn drop(&mut self) {
                unsafe {
                    libc::closedir(self.0);
                }
            }
        }
        let _guard = Guard(dir);
        let mut names = vec![];
        loop {
            #[cfg(target_os = "linux")]
            unsafe {
                *libc::__errno_location() = 0;
            }
            #[cfg(target_os = "macos")]
            unsafe {
                *libc::__error() = 0;
            }
            let item = unsafe { libc::readdir(dir) };
            if item.is_null() {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(0) {
                    return Err(error.into());
                }
                break;
            }
            let name = unsafe { std::ffi::CStr::from_ptr((*item).d_name.as_ptr()) }.to_bytes();
            if name != b"." && name != b".." {
                names.push(OsString::from_vec(name.to_vec()));
            }
            ensure!(
                names.len() <= 100_000,
                "cp directory exceeds 100000 entries"
            );
        }
        names.sort();
        Ok(names)
    }
    fn read(&self, path: &Path, output: &mut File) -> anyhow::Result<()> {
        let mut input = self.open(path, libc::O_RDONLY)?;
        ensure!(
            input.metadata()?.is_file(),
            "cp source is not a regular file"
        );
        io::copy(&mut input, output)?;
        Ok(())
    }
    fn write(&self, path: &Path, input: &mut File, mode: u32) -> anyhow::Result<()> {
        let mut output = self.open(path, libc::O_WRONLY | libc::O_CREAT)?;
        ensure!(
            output.metadata()?.is_file(),
            "cp destination is not a regular file"
        );
        ensure!(
            output.metadata()?.nlink() == 1,
            "cp refuses hard-linked host destinations"
        );
        output.set_len(0)?;
        io::copy(input, &mut output)?;
        output.set_permissions(fs::Permissions::from_mode(mode & 0o777))?;
        output.sync_all()?;
        Ok(())
    }
    fn mkdir(&self, path: &Path) -> anyhow::Result<()> {
        let parent = self.open(
            path.parent().unwrap_or(Path::new("")),
            libc::O_RDONLY | libc::O_DIRECTORY,
        )?;
        let name = CString::new(
            path.file_name()
                .context("invalid directory name")?
                .as_bytes(),
        )?;
        ensure!(
            unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } == 0,
            "{}",
            io::Error::last_os_error()
        );
        Ok(())
    }
    fn chmod(&self, path: &Path, mode: u32) -> anyhow::Result<()> {
        self.open(path, libc::O_RDONLY)?
            .set_permissions(fs::Permissions::from_mode(mode & 0o777))?;
        Ok(())
    }
}

struct Guest<'a> {
    store: &'a Store,
    instance: &'a Instance,
}
impl Guest<'_> {
    fn connect(&self, request: FileRequest) -> anyhow::Result<UnixStream> {
        let mut stream = self.store.connect(self.instance)?;
        GuestFrameWrite::write_frame(&mut stream, &Request::File { request })?;
        Ok(stream)
    }
    fn value(&self, request: FileRequest) -> anyhow::Result<Option<serde_json::Value>> {
        match GuestFrameRead::read_frame(&mut self.connect(request)?)? {
            Reply::Value { value } => Ok(Some(value)),
            Reply::Failure {
                errno: libc::ENOENT,
                ..
            } => Ok(None),
            Reply::Failure { message, .. } | Reply::Error { message } => bail!("{message}"),
            _ => bail!("invalid guest file reply"),
        }
    }
    fn path(path: &Path) -> PathBuf {
        Path::new("/").join(path)
    }
}
impl Tree for Guest<'_> {
    fn stat(&self, path: &Path) -> anyhow::Result<Option<Entry>> {
        let Some(value) = self.value(FileRequest::Stat {
            path: Self::path(path),
        })?
        else {
            return Ok(None);
        };
        ensure!(
            value["isSymlink"] == false,
            "cp does not follow symlink endpoints"
        );
        Ok(Some(Entry {
            directory: value["type"] == "dir",
            mode: value["mode"].as_u64().context("invalid guest mode")? as u32 & 0o777,
        }))
    }
    fn names(&self, path: &Path) -> anyhow::Result<Vec<OsString>> {
        let value = self
            .value(FileRequest::List {
                path: Self::path(path),
            })?
            .context("guest directory disappeared")?;
        value
            .as_array()
            .context("invalid directory reply")?
            .iter()
            .map(|value| {
                let name = value["name"].as_str().context("invalid guest filename")?;
                ensure!(
                    normal(Path::new(name))? == Path::new(name)
                        && Path::new(name).components().count() == 1,
                    "unsafe guest filename"
                );
                Ok(name.into())
            })
            .collect()
    }
    fn read(&self, path: &Path, output: &mut File) -> anyhow::Result<()> {
        let mut stream = self.connect(FileRequest::Read {
            path: Self::path(path),
        })?;
        loop {
            match GuestFrameRead::read_frame(&mut stream)? {
                Reply::Ready => {}
                Reply::Output { stream: 1, bytes } => output.write_all(&bytes)?,
                Reply::Exit { code: 0 } => return Ok(()),
                Reply::Failure { message, .. } | Reply::Error { message } => bail!("{message}"),
                _ => bail!("invalid guest read reply"),
            }
        }
    }
    fn write(&self, path: &Path, input: &mut File, mode: u32) -> anyhow::Result<()> {
        let mut stream = self.connect(FileRequest::Write {
            path: Self::path(path),
            mode: mode & 0o777,
        })?;
        match GuestFrameRead::read_frame(&mut stream)? {
            Reply::Ready => {}
            Reply::Failure { message, .. } | Reply::Error { message } => bail!("{message}"),
            _ => bail!("invalid guest write admission"),
        }
        let mut bytes = [0; 16384];
        loop {
            let count = input.read(&mut bytes)?;
            if count == 0 {
                break;
            }
            GuestFrameWrite::write_frame(
                &mut stream,
                &StdinFrame::Data {
                    bytes: bytes[..count].to_vec(),
                },
            )?;
        }
        GuestFrameWrite::write_frame(&mut stream, &StdinFrame::Eof {})?;
        match GuestFrameRead::read_frame(&mut stream)? {
            Reply::Value { .. } => Ok(()),
            Reply::Failure { message, .. } | Reply::Error { message } => bail!("{message}"),
            _ => bail!("invalid guest write completion"),
        }
    }
    fn mkdir(&self, path: &Path) -> anyhow::Result<()> {
        self.value(FileRequest::MakeDir {
            path: Self::path(path),
            mode: 0o700,
        })?
        .context("guest directory creation failed")?;
        Ok(())
    }
    fn chmod(&self, path: &Path, mode: u32) -> anyhow::Result<()> {
        self.value(FileRequest::Chmod {
            path: Self::path(path),
            mode: mode & 0o777,
        })?
        .context("guest chmod failed")?;
        Ok(())
    }
}

// Watch targets are exact paths, unlike `cp`'s directory destination rules.
// Never fall back to offline writes if the watched generation goes away.
pub(super) fn sync_watched_file(
    store: &Store,
    instance: &Instance,
    target: &Path,
    source: Option<File>,
) -> anyhow::Result<()> {
    let guest = Guest { store, instance };
    let destination = normal(target)?;
    ensure!(
        !destination.as_os_str().is_empty(),
        "cannot sync to guest root"
    );
    for parent in destination
        .ancestors()
        .skip(1)
        .filter(|p| !p.as_os_str().is_empty())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        match guest.stat(parent)? {
            Some(entry) => ensure!(entry.directory, "watch target traverses a file"),
            None if source.is_none() => return Ok(()),
            None => guest.mkdir(parent)?,
        }
    }
    let existing = guest.stat(&destination)?;
    ensure!(
        !existing.as_ref().is_some_and(|e| e.directory),
        "watch refuses to replace or remove a directory"
    );
    if let Some(mut file) = source {
        let metadata = file.metadata()?;
        ensure!(metadata.is_file(), "watch source is not a regular file");
        guest.write(&destination, &mut file, metadata.mode() & 0o777)?;
    } else if existing.is_some() {
        guest.value(FileRequest::Remove {
            path: Guest::path(&destination),
        })?;
    }
    Ok(())
}

struct Offline {
    wal_objects: PathBuf,
    core: FilesystemService,
    _image: ImageRoot,
}

fn require_current_upper(directory: &Path) -> anyhow::Result<()> {
    let marker = directory.join("fork-redo").symlink_metadata();
    ensure!(
        matches!(marker, Err(ref e) if e.kind() == io::ErrorKind::NotFound),
        "fork upper is frozen at capture. Use live cp or offline WAL recovery"
    );
    Ok(())
}

impl Offline {
    fn new(store: &Store, instance: &Instance, path: &Path) -> anyhow::Result<Self> {
        ensure!(
            instance.config.mounts.iter().all(|mount| {
                let target = mount.target.strip_prefix("/").unwrap_or(&mount.target);
                !path.starts_with(target) && !target.starts_with(path)
            }),
            "stopped cp cannot traverse mount targets; use a running container"
        );
        let image = store.open_image(&instance.image)?;
        let root = image.rootfs().to_owned();
        let directory = store.directory(&instance.id);
        require_current_upper(&directory)?;
        // Reopen the existing backing model, just as the VM/build path does.
        // Core honors a persisted private marker; cp must never convert an
        // unmarked, nonempty upper into a different ownership model.
        let core = FilesystemService::new_for_image(
            pvisor_overlay_core::OverlayLayout::new(vec![root.clone()], root)?,
            directory.join("upper"),
            directory.join("work"),
            0,
        )?;
        Ok(Self {
            core,
            wal_objects: directory.join("work/branch-wal/objects"),
            _image: image,
        })
    }
    // Stopped cp bypasses WAL replay. Never truncate or change xattrs on
    // a checkpoint inode, even when the caller can override host mode bits.
    fn writable_upper(&self, path: &Path, truncate: bool) -> anyhow::Result<PathBuf> {
        use std::os::unix::fs::MetadataExt;
        let upper = if truncate {
            self.core
                .prepare_open(path, libc::O_WRONLY | libc::O_TRUNC)?
        } else {
            self.core.copy_up(path)?
        };
        let m = upper.symlink_metadata()?;
        if m.is_file() && m.nlink() > 1 && self.wal_objects.try_exists()? {
            for entry in fs::read_dir(&self.wal_objects)? {
                let pin = entry?.metadata()?;
                ensure!(
                    (m.dev(), m.ino()) != (pin.dev(), pin.ino()),
                    "use running cp to modify a shared WAL checkpoint file"
                );
            }
        }
        Ok(upper)
    }

    fn check(&self, path: &Path) -> anyhow::Result<()> {
        for parent in path.ancestors().skip(1) {
            ensure!(
                self.core.metadata(parent)?.is_dir(),
                "cp cannot traverse guest symlinks"
            );
        }
        Ok(())
    }
}
impl Tree for Offline {
    fn stat(&self, path: &Path) -> anyhow::Result<Option<Entry>> {
        self.check(path)?;
        match self.core.metadata(path) {
            Ok(metadata) => {
                let mut attr = entry(metadata)?;
                let resolved = self
                    .core
                    .resolve_checked(path)?
                    .context("copy source disappeared")?;
                if let Ok(value) =
                    sys::get_xattr(&resolved.path, OsStr::new("user.containers.override_stat"))
                {
                    let value = std::str::from_utf8(&value)?;
                    if let Some(mode) = value.rsplit(':').next() {
                        attr.mode = u32::from_str_radix(mode, 8)? & 0o777;
                    }
                }
                Ok(Some(attr))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
    fn names(&self, path: &Path) -> anyhow::Result<Vec<OsString>> {
        self.check(path)?;
        let mut names = vec![];
        for (name, _) in self.core.directory_candidates(path)? {
            if self.core.resolve_checked(&path.join(&name))?.is_some() {
                names.push(name);
            }
        }
        Ok(names)
    }
    fn read(&self, path: &Path, output: &mut File) -> anyhow::Result<()> {
        self.check(path)?;
        let resolved = self
            .core
            .resolve_checked(path)?
            .context("copy source missing")?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&resolved.path)?;
        let metadata = file.metadata()?;
        ensure!(metadata.is_file(), "cp source must be a regular file");
        let delta = if resolved.is_upper {
            self.core.delta_file(path, &metadata)?
        } else {
            None
        };
        let mut offset = 0;
        let mut buffer = [0; 16384];
        loop {
            let count = if let Some(delta) = &delta
                && let Some(count) = delta.read(output, offset, 128 << 10)?
            {
                count
            } else if let Some(bytes) = backend::read_at(&resolved.path, offset, 16384)? {
                output.write_all(&bytes)?;
                bytes.len()
            } else {
                let count = file.read_at(&mut buffer, offset)?;
                output.write_all(&buffer[..count])?;
                count
            };
            if count == 0 {
                return Ok(());
            }
            offset += count as u64;
        }
    }
    fn write(&self, path: &Path, input: &mut File, mode: u32) -> anyhow::Result<()> {
        self.check(path)?;
        let mut file = if self.stat(path)?.is_some() {
            let upper = self.writable_upper(path, true)?;
            OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(upper)?
        } else {
            self.core
                .create_file(path, 0o600, libc::O_WRONLY | libc::O_NOFOLLOW)?
        };
        let metadata = file.metadata()?;
        ensure!(metadata.is_file(), "cp destination must be a regular file");
        let delta = self.core.delta_file(path, &metadata)?;
        file.set_len(0)?;
        if let Some(delta) = delta {
            delta.promote()?;
        }
        io::copy(input, &mut file)?;
        file.sync_all()?;
        self.chmod(path, mode)
    }
    fn mkdir(&self, path: &Path) -> anyhow::Result<()> {
        self.check(path)?;
        self.core.create_dir(path, 0o700)?;
        Ok(())
    }
    fn chmod(&self, path: &Path, mode: u32) -> anyhow::Result<()> {
        let upper = self.writable_upper(path, false)?;
        sys::set_xattr(
            &upper,
            OsStr::new("user.containers.override_stat"),
            format!("0:0:0{:o}", mode & 0o777).as_bytes(),
            0,
        )?;
        Ok(())
    }
}

struct CopyMode {
    contents: bool,
    destination_directory: bool,
}

impl CopyMode {
    fn from_paths(source: &Path, destination: &Path) -> Self {
        // Normalization discards trailing slash and /. semantics.
        let raw = destination.as_os_str().as_bytes();
        Self {
            contents: source.as_os_str().as_bytes().ends_with(b"/."),
            destination_directory: raw.ends_with(b"/")
                || raw.ends_with(b"/.")
                || raw == b"."
                || raw == b"..",
        }
    }
}

fn transfer(
    source: &dyn Tree,
    from: &Path,
    destination: &dyn Tree,
    to: &Path,
    mode: CopyMode,
    scratch: &Path,
) -> anyhow::Result<()> {
    let source_entry = source.stat(from)?.context("cp source does not exist")?;
    ensure!(
        !mode.contents || source_entry.directory,
        "source /. requires a directory"
    );
    let destination_entry = destination.stat(to)?;
    if !source_entry.directory && mode.destination_directory {
        ensure!(
            destination_entry
                .as_ref()
                .is_some_and(|entry| entry.directory),
            "cp destination ending in '/' must be an existing directory"
        );
    }
    let target = match destination_entry {
        Some(entry) if entry.directory && !mode.contents => {
            to.join(from.file_name().context("source needs a basename")?)
        }
        _ => to.to_owned(),
    };
    let parent = target.parent().unwrap_or(Path::new(""));
    ensure!(
        destination
            .stat(parent)?
            .is_some_and(|entry| entry.directory),
        "cp destination parent must already exist"
    );
    Destination::Tree(destination).walk(source, from, &target, scratch, 0, &mut 100_000)
}

enum Destination<'a> {
    Tree(&'a dyn Tree),
    Tar(&'a mut tar::Builder<File>),
}

impl Destination<'_> {
    fn walk(
        &mut self,
        source: &dyn Tree,
        from: &Path,
        to: &Path,
        scratch: &Path,
        depth: u32,
        budget: &mut usize,
    ) -> anyhow::Result<()> {
        ensure!(
            depth <= 128 && *budget > 0,
            "cp tree exceeds depth/entry limits"
        );
        *budget -= 1;
        let attr = source
            .stat(from)?
            .context("copy source does not exist or disappeared")?;
        let existing = match self {
            Self::Tree(tree) => tree.stat(to)?,
            Self::Tar(_) => None,
        };
        if !attr.directory {
            ensure!(
                existing.is_none_or(|entry| !entry.directory),
                "cannot copy a file over a directory"
            );
            let mut file = tempfile::tempfile_in(scratch)?;
            source.read(from, &mut file)?;
            file.rewind()?;
            match self {
                Self::Tree(tree) => tree.write(to, &mut file, attr.mode)?,
                Self::Tar(archive) => {
                    let mut header = tar::Header::new_gnu();
                    header.set_mode(attr.mode);
                    header.set_entry_type(tar::EntryType::Regular);
                    header.set_size(file.metadata()?.len());
                    archive.append_data(&mut header, to, file)?;
                }
            }
            return Ok(());
        }
        ensure!(
            existing.as_ref().is_none_or(|entry| entry.directory),
            "cannot copy a directory over a file"
        );
        match self {
            Self::Tree(tree) if existing.is_none() => tree.mkdir(to)?,
            Self::Tar(archive) if !to.as_os_str().is_empty() => {
                let mut header = tar::Header::new_gnu();
                header.set_mode(attr.mode);
                header.set_entry_type(tar::EntryType::Directory);
                header.set_size(0);
                archive.append_data(&mut header, to, io::empty())?;
            }
            _ => {}
        }
        for name in source.names(from)? {
            ensure!(
                Path::new(&name).file_name() == Some(name.as_os_str()),
                "invalid copy entry name"
            );
            self.walk(
                source,
                &from.join(&name),
                &to.join(name),
                scratch,
                depth + 1,
                budget,
            )?;
        }
        if existing.is_none()
            && let Self::Tree(tree) = self
        {
            tree.chmod(to, attr.mode)?;
        }
        Ok(())
    }
}

impl Store {
    /// Export a stopped container Session's merged rootfs as tar. Attached volume
    /// contents are excluded: the underlying image/upper directory is exported.
    /// The catalog fence prevents startup/removal for the whole operation.
    /// Live/staged Sessions and unsupported special files/capabilities fail
    /// explicitly; this operation never pauses, starts or signals a workload.
    /// Bytes are privately spooled before streaming, so source errors emit none;
    /// output I/O failures can follow partial output. No image metadata is saved.
    pub fn export_rootfs(&self, selector: &str, output: &mut impl Write) -> anyhow::Result<()> {
        let _guard = self.lock()?;
        let instance = self.resolve(selector)?;
        ensure!(
            !self.active(&instance)?
                && !matches!(instance.state.as_str(), "starting" | "restarting"),
            "live rootfs export is unsupported; stop the Session first"
        );
        ensure!(
            !instance.config.mounts.iter().any(|mount| mount.staged),
            "rootfs export refuses staged Sessions"
        );
        let image = self.open_image(&instance.image)?;
        let directory = self.directory(&instance.id);
        require_current_upper(&directory)?;
        let core = OverlayCore::new(
            vec![image.rootfs().to_owned()],
            directory.join("upper"),
            Some(directory.join("work")),
        )?;
        let temporary = tempfile::tempdir_in(&self.root)?;
        let archive = temporary.path().join("rootfs.tar");
        build::export_filesystem(&core, &archive)?;
        io::copy(&mut File::open(archive)?, output)?;
        Ok(())
    }

    /// Copy ordinary files/directories out of a running or stopped container.
    /// Guest paths are root-relative, never host paths. Uses native guest file
    /// streams when live, or the merged OverlayCore under the catalog fence when
    /// stopped; never starts a workload. Host owners remain the invoking UID.
    /// Symlinks/special files, ownership preservation, staged
    /// containers and stopped mount-target traversal are explicitly unsupported.
    /// Copies are not snapshots or transactions; failure can leave partial output.
    /// Each file is spooled privately before destination mutation. Directory
    /// copies are bounded to 100000 entries/depth 128; live lists allow 1024 per
    /// directory. Source `/.` copies contents rather than the directory itself.
    pub fn copy_from(
        &self,
        selector: &str,
        source: &Path,
        destination: &Path,
    ) -> anyhow::Result<()> {
        let mode = CopyMode::from_paths(source, destination);
        let source = normal(source)?;
        let (host, target) = Host::endpoint(destination)?;
        self.with_copy_tree(selector, &source, |tree| {
            transfer(tree, &source, &host, &target, mode, &self.root)
        })
    }

    /// Write a tar of a guest file or directory using the same source restrictions
    /// and traversal limits as [`Self::copy_from`]. Names are relative to the
    /// source parent; a trailing `/.` selects only the directory contents.
    /// Spool privately before releasing the copy fence so a slow output cannot
    /// block lifecycle operations. Only output errors can leave partial output.
    pub fn copy_archive(
        &self,
        selector: &str,
        source: &Path,
        output: &mut impl Write,
    ) -> anyhow::Result<()> {
        let contents = source.as_os_str().as_bytes().ends_with(b"/.");
        let source = normal(source)?;
        let mut file = self.with_copy_tree(selector, &source, |tree| {
            let entry = tree.stat(&source)?.context("cp source does not exist")?;
            ensure!(
                !contents || entry.directory,
                "source /. requires a directory"
            );
            let name = if contents {
                Path::new("")
            } else {
                Path::new(source.file_name().unwrap_or_default())
            };
            let mut archive = tar::Builder::new(tempfile::tempfile_in(&self.root)?);
            Destination::Tar(&mut archive).walk(
                tree,
                &source,
                name,
                &self.root,
                0,
                &mut 100_000,
            )?;
            Ok(archive.into_inner()?)
        })?;
        file.rewind()?;
        io::copy(&mut file, output)?;
        output.flush()?;
        Ok(())
    }

    /// Copy ordinary host files/directories into a container, with the same
    /// fencing, bounds and unsupported cases as [`Self::copy_from`]. New guest
    /// files use root ownership; basic permission bits are retained, not
    /// setuid/setgid, xattrs or timestamps. Read-only live mounts reject writes.
    /// Destination parents must exist; omitted guest leading slash means root.
    pub fn copy_to(&self, source: &Path, selector: &str, destination: &Path) -> anyhow::Result<()> {
        let mode = CopyMode::from_paths(source, destination);
        let (host, from) = Host::endpoint(source)?;
        let destination = normal(destination)?;
        self.with_copy_tree(selector, &destination, |tree| {
            transfer(&host, &from, tree, &destination, mode, &self.root)
        })
    }

    fn with_copy_tree<T>(
        &self,
        selector: &str,
        guest_path: &Path,
        copy: impl FnOnce(&dyn Tree) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let guard = self.lock()?;
        let instance = self.resolve(selector)?;
        ensure!(
            !instance.config.mounts.iter().any(|mount| mount.staged),
            "cp refuses staged containers"
        );
        if self.active(&instance)? {
            ensure!(instance.state == "running", "container is not ready for cp");
            // Only offline transfers need the catalog fence during I/O.
            drop(guard);
            copy(&Guest {
                store: self,
                instance: &instance,
            })
        } else {
            ensure!(
                !matches!(instance.state.as_str(), "starting" | "restarting"),
                "container lifecycle is unsettled"
            );
            copy(&Offline::new(self, &instance, guest_path)?)
        }
    }
}

#[cfg(test)]
mod segmented_tests {
    use super::*;

    #[rstest::rstest]
    #[case::ordinary("src", "dst", false, false)]
    #[case::contents("src/.", "dst", true, false)]
    #[case::directory("src/", "dst/", false, true)]
    #[case::both("src/.", "dst/.", true, true)]
    #[case::current("src", ".", false, true)]
    #[case::parent("src", "..", false, true)]
    fn copy_mode_uses_original_path_syntax(
        #[case] source: &str,
        #[case] destination: &str,
        #[case] contents: bool,
        #[case] directory: bool,
    ) {
        let mode = CopyMode::from_paths(Path::new(source), Path::new(destination));
        assert_eq!(mode.contents, contents);
        assert_eq!(mode.destination_directory, directory);
    }

    #[rstest::rstest]
    fn stopped_upper_follows_persistent_branch_mode() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        require_current_upper(dir.path())?;
        fs::write(dir.path().join("fork-redo"), b"/private/archive")?;
        assert!(require_current_upper(dir.path()).is_err());
        Ok(())
    }
}
