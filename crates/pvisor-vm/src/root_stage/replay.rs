use model::{MAX_FILE_BYTES, Namespace, Operation, Outcome, Record, wire::replay_prefix};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions, Permissions},
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, FileExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

const MAX_ENTRIES: usize = 4096;

fn create_socket_node(path: &Path) -> io::Result<()> {
    // Only the guest owns the endpoint. The backing tree needs an inert inode.
    #[cfg(target_os = "linux")]
    {
        let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: name is NUL-terminated and lives through mknod.
        if unsafe { libc::mknod(name.as_ptr(), libc::S_IFSOCK | 0o600, 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::{fs::symlink, net::UnixDatagram};

        match UnixDatagram::bind(path) {
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::InvalidInput => {
                // A private alias keeps bind within sun_path even on another volume.
                let parent = path
                    .parent()
                    .ok_or_else(|| invalid("missing socket parent"))?;
                let short = tempfile::Builder::new()
                    .permissions(Permissions::from_mode(0o700))
                    .tempdir_in("/tmp")?;
                let alias = short.path().join("dir");
                symlink(std::path::absolute(parent)?, &alias)?;
                tempfile::Builder::new()
                    .make_in(alias, |name| UnixDatagram::bind(name))?
                    .into_temp_path()
                    .persist_noclobber(path)?;
            }
            Err(err) => return Err(err),
        }
    }
    fs::set_permissions(path, Permissions::from_mode(0o600))
}

fn create_fifo_node(path: &Path) -> io::Result<()> {
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: name is NUL-terminated and valid throughout mkfifo.
    if unsafe { libc::mkfifo(name.as_ptr(), 0o600) } != 0 {
        return Err(io::Error::last_os_error());
    }
    fs::set_permissions(path, Permissions::from_mode(0o600))
}

fn record_endpoint_attrs(
    upper: &Path,
    path: &Path,
    (uid, gid, mode): (u32, u32, u16),
) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    return crate::devices::virtio::fs::record_wal_special(upper, path, (uid, gid), mode);
    #[cfg(target_os = "macos")]
    {
        let _ = upper;
        guest_stat::write(path, format!("{uid}:{gid}:0{mode:o}").as_bytes())
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

const OPAQUE_MARKER: &str = ".wh..wh..opq";

fn reserved_overlay_name(name: &OsStr) -> bool {
    let prefix = name.as_bytes().get(..4);
    prefix == Some(b".wh.")
        || cfg!(target_os = "macos") && prefix.is_some_and(|p| p.eq_ignore_ascii_case(b".wh."))
}

fn whiteout_marker(name: &OsStr) -> OsString {
    let mut path = OsString::from(".wh.");
    path.push(name);
    path
}

fn materialize_whiteout(path: &Path) -> io::Result<()> {
    let name = path
        .file_name()
        .ok_or_else(|| invalid("missing whiteout name"))?;
    let marker = whiteout_marker(name);
    if marker == ".wh..pvisor-root-metadata"
        || marker == ".wh..pvisor-socket-metadata"
        || marker == OPAQUE_MARKER
    {
        return Err(invalid("whiteout conflicts with root metadata marker"));
    }
    File::create_new(path.with_file_name(marker))?;
    fs::remove_file(path)
}

#[derive(Clone)]
struct Stage {
    tree: StageTree,
    view: Namespace,
}

#[derive(Clone)]
struct StageTree {
    directories: BTreeMap<u64, PathBuf>,
    directory_modes: BTreeMap<u64, Permissions>,
    names: BTreeMap<u64, BTreeSet<(u64, OsString)>>,
    guest_attrs: BTreeMap<u64, (u32, u32, u16)>,
    whiteouts: BTreeSet<u64>,
}

impl Stage {
    fn is_opaque(&self, directory: u64) -> bool {
        self.view
            .directory_xattrs(directory)
            .any(|(name, value)| name == b"user.overlay.opaque" && value == b"y")
    }

    fn create(source: &Path, stage: &Path, baseline: u64, generation: u64) -> io::Result<Self> {
        let source = source.canonicalize()?;
        let parent = stage
            .parent()
            .ok_or_else(|| invalid("stage needs a parent"))?;
        let parent = parent.canonicalize()?;
        if parent.starts_with(&source) {
            return Err(invalid("stage must be outside the frozen baseline"));
        }
        let stage = parent.join(
            stage
                .file_name()
                .ok_or_else(|| invalid("invalid stage name"))?,
        );
        fs::DirBuilder::new().mode(0o700).create(&stage)?;
        let mut directories = BTreeMap::from([(1, stage.clone())]);
        let mut pending = VecDeque::from([(1, source)]);
        let mut entries = Vec::new();
        let mut writable_baseline = BTreeSet::new();
        let mut file_names = BTreeMap::new();
        let mut directory_modes = BTreeMap::new();
        while let Some((directory, source)) = pending.pop_front() {
            let mut names = fs::read_dir(&source)?.collect::<io::Result<Vec<_>>>()?;
            names.sort_unstable_by_key(|entry| entry.file_name());
            let target = directories[&directory].clone();
            directory_modes.insert(directory, fs::metadata(&source)?.permissions());
            if let Some(value) = guest_stat::read(&source)? {
                guest_stat::write(&target, &value)?;
            }
            for entry in names {
                let name = entry.file_name();
                let key = name.as_bytes();
                if entries.len() == MAX_ENTRIES || std::str::from_utf8(key).is_err() {
                    return Err(invalid("unsupported baseline size or name"));
                }
                let object = entries.len() as u64 + 1;
                let destination = target.join(&name);
                let kind = entry.file_type()?;
                if kind.is_dir() {
                    fs::DirBuilder::new().mode(0o700).create(&destination)?;
                    directories.insert(object + 1, destination);
                    pending.push_back((object + 1, entry.path()));
                } else if !kind.is_file() {
                    return Err(invalid("unsupported baseline type"));
                } else {
                    let attrs = entry.path().symlink_metadata()?;
                    if attrs.nlink() != 1 {
                        return Err(invalid("unsupported baseline alias"));
                    }
                    fs::copy(entry.path(), &destination)?;
                    // Darwin's file copy includes xattrs. Linux copies regular file data and mode.
                    #[cfg(target_os = "linux")]
                    if let Some(value) = guest_stat::read(&entry.path())? {
                        let private_mode = attrs.mode() & 0o200 == 0;
                        if private_mode {
                            fs::set_permissions(&destination, Permissions::from_mode(0o600))?;
                        }
                        guest_stat::write(&destination, &value)?;
                        if private_mode {
                            fs::set_permissions(&destination, attrs.permissions())?;
                        }
                    }
                    if attrs.len() <= MAX_FILE_BYTES
                        && attrs.mode() & 0o200 != 0
                        && attrs.mode() & 0o6000 == 0
                    {
                        writable_baseline.insert(object);
                    }
                    file_names.insert(object, BTreeSet::from([(directory, name.clone())]));
                }
                entries.push((directory, key.to_vec(), object));
            }
        }
        let mut view = Namespace::new(
            baseline,
            generation,
            directories.keys().copied().collect(),
            entries,
            usize::MAX,
        )
        .map_err(|error| invalid(format!("baseline: {error:?}")))?;
        view.admit_baseline_writes(writable_baseline.iter().copied());
        Ok(Self {
            tree: StageTree {
                directories,
                directory_modes,
                names: file_names,
                guest_attrs: BTreeMap::new(),
                whiteouts: BTreeSet::new(),
            },
            view,
        })
    }
}

mod guest_stat {
    use super::*;
    use std::ffi::{CString, c_char, c_void};
    const KEY: &std::ffi::CStr = c"user.containers.override_stat";
    #[cfg(target_os = "macos")]
    const XATTR_NOFOLLOW: i32 = 1;

    unsafe extern "C" {
        #[cfg_attr(target_os = "linux", link_name = "lgetxattr")]
        #[cfg_attr(target_os = "macos", link_name = "getxattr")]
        fn get(
            path: *const c_char,
            name: *const c_char,
            value: *mut c_void,
            size: usize,
            #[cfg(target_os = "macos")] position: u32,
            #[cfg(target_os = "macos")] flags: i32,
        ) -> isize;
        #[cfg_attr(target_os = "linux", link_name = "lsetxattr")]
        #[cfg_attr(target_os = "macos", link_name = "setxattr")]
        fn set(
            path: *const c_char,
            name: *const c_char,
            value: *const c_void,
            size: usize,
            #[cfg(target_os = "macos")] position: u32,
            flags: i32,
        ) -> i32;
    }

    pub(super) fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
        read_named(path, KEY)
    }

    pub(super) fn read_named(path: &Path, key: &std::ffi::CStr) -> io::Result<Option<Vec<u8>>> {
        read_bounded(path, key, &mut [0u8; 128])
    }

    pub(super) fn read_bounded(
        path: &Path,
        key: &std::ffi::CStr,
        buf: &mut [u8],
    ) -> io::Result<Option<Vec<u8>>> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: both C strings and the bounded output buffer live across get.
        let n = unsafe {
            get(
                path.as_ptr(),
                key.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                #[cfg(target_os = "macos")]
                0,
                #[cfg(target_os = "macos")]
                XATTR_NOFOLLOW,
            )
        };
        if n >= 0 {
            return Ok(Some(buf[..n as usize].to_vec()));
        }
        let error = io::Error::last_os_error();
        #[cfg(target_os = "macos")]
        const ABSENT: i32 = 93; // ENOATTR
        #[cfg(target_os = "linux")]
        const ABSENT: i32 = 61; // ENODATA
        if error.raw_os_error() == Some(ABSENT) || error.kind() == io::ErrorKind::Unsupported {
            Ok(None)
        } else {
            Err(error)
        }
    }

    pub(super) fn write(path: &Path, value: &[u8]) -> io::Result<()> {
        write_named(path, KEY, value)
    }

    pub(super) fn write_named(path: &Path, key: &std::ffi::CStr, value: &[u8]) -> io::Result<()> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: both C strings and the counted input live across set.
        let result = unsafe {
            set(
                path.as_ptr(),
                key.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
                #[cfg(target_os = "macos")]
                XATTR_NOFOLLOW,
            )
        };
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

fn restore_file_xattrs(view: &Namespace, object: u64, path: &Path) -> io::Result<()> {
    if let Some(attrs) = view.file_xattrs(object) {
        for (key, value) in attrs {
            guest_stat::write_named(path, &std::ffi::CString::new(key.as_slice())?, value)?;
        }
    }
    Ok(())
}

fn exchange(source: &Path, target: &Path) -> io::Result<()> {
    use std::ffi::CString;
    let from = CString::new(source.as_os_str().as_bytes())?;
    let to = CString::new(target.as_os_str().as_bytes())?;
    #[cfg(target_os = "macos")]
    let rc = {
        use std::ffi::{c_char, c_int, c_uint};
        unsafe extern "C" {
            fn renamex_np(from: *const c_char, to: *const c_char, flags: c_uint) -> c_int;
        }
        unsafe { renamex_np(from.as_ptr(), to.as_ptr(), 2) }
    };
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    let rc = {
        use std::ffi::c_long;
        // The standalone receiver uses only std. Static musl lacks a renameat2 wrapper.
        #[cfg(target_arch = "x86_64")]
        const SYS_RENAMEAT2: c_long = 316;
        #[cfg(target_arch = "aarch64")]
        const SYS_RENAMEAT2: c_long = 276;
        unsafe extern "C" {
            fn syscall(number: c_long, ...) -> c_long;
        }
        unsafe {
            syscall(
                SYS_RENAMEAT2,
                -100i32,
                from.as_ptr(),
                -100i32,
                to.as_ptr(),
                2u32,
            )
        }
    };
    #[cfg(all(
        target_os = "linux",
        not(any(target_arch = "x86_64", target_arch = "aarch64"))
    ))]
    let rc = {
        use std::ffi::{c_char, c_int, c_uint};
        unsafe extern "C" {
            fn renameat2(
                fromfd: c_int,
                from: *const c_char,
                tofd: c_int,
                to: *const c_char,
                flags: c_uint,
            ) -> c_int;
        }
        unsafe { renameat2(-100, from.as_ptr(), -100, to.as_ptr(), 2) }
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

impl StageTree {
    fn path(&self, directory: u64, name: &[u8]) -> PathBuf {
        self.directories[&directory].join(OsStr::from_bytes(name))
    }

    fn file_path(&self, object: u64) -> Option<PathBuf> {
        let (dir, name) = self.names.get(&object)?.first()?;
        Some(self.directories[dir].join(name))
    }

    fn add_name(&mut self, object: u64, directory: u64, name: &[u8]) {
        self.names
            .entry(object)
            .or_default()
            .insert((directory, OsStr::from_bytes(name).to_owned()));
    }

    fn remove_name(&mut self, object: u64, directory: u64, name: &[u8]) {
        if let Some(names) = self.names.get_mut(&object) {
            names.remove(&(directory, OsStr::from_bytes(name).to_owned()));
            if names.is_empty() {
                self.names.remove(&object);
            }
        }
    }

    fn finish_owner(&self, object: u64) -> io::Result<()> {
        let Some(&(uid, gid, mode)) = self.guest_attrs.get(&object) else {
            return Ok(());
        };
        let value = format!("{uid}:{gid}:0{mode:o}");
        if let Some(directory) = self.directories.get(&(object + 1)) {
            guest_stat::write(directory, value.as_bytes())?;
        } else if let Some(file) = self.file_path(object) {
            let attrs = file.symlink_metadata()?;
            if attrs.file_type().is_socket() || attrs.file_type().is_fifo() {
                return record_endpoint_attrs(&self.directories[&2], &file, (uid, gid, mode));
            }
            if !attrs.is_file() {
                return Err(invalid("ownership requires a regular file"));
            }
            let native = attrs.mode() & 0o7777;
            if native & 0o200 == 0 {
                fs::set_permissions(&file, Permissions::from_mode(0o600))?;
            }
            guest_stat::write(&file, value.as_bytes())?;
            let final_mode = u32::from(mode & 0o1777);
            if native & 0o200 == 0 || native != final_mode {
                fs::set_permissions(file, Permissions::from_mode(final_mode))?;
            }
        }
        Ok(())
    }

    fn create_whiteout(&mut self, directory: u64, name: &[u8], object: u64) -> io::Result<()> {
        let target = self.path(directory, name);
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&target)?;
        guest_stat::write_named(&target, c"user.pvisor.virtual_node", b"c:0:0")?;
        file.set_permissions(Permissions::from_mode(0o000))?;
        self.whiteouts.insert(object);
        self.add_name(object, directory, name);
        Ok(())
    }

    fn apply(&mut self, record: &Record) -> io::Result<Option<File>> {
        match record.operation() {
            Operation::DirectoryXattr { .. } | Operation::FileXattr { .. } => Ok(()),
            Operation::Exchange {
                from_directory,
                from,
                to_directory,
                to,
            } => {
                let Outcome::Renamed {
                    object,
                    replaced: Some(other),
                } = record.result()
                else {
                    return Err(invalid("missing exchange endpoints"));
                };
                let source = self.path(*from_directory, from);
                let target = self.path(*to_directory, to);
                exchange(&source, &target)?;
                for path in self.directories.values_mut() {
                    if let Ok(rest) = path.strip_prefix(&source) {
                        *path = target.join(rest);
                    } else if let Ok(rest) = path.strip_prefix(&target) {
                        *path = source.join(rest);
                    }
                }
                for (id, old_dir, old_name, new_dir, new_name) in [
                    (object, *from_directory, from, *to_directory, to),
                    (other, *to_directory, to, *from_directory, from),
                ] {
                    if self.names.contains_key(&id) {
                        self.remove_name(id, old_dir, old_name);
                        self.add_name(id, new_dir, new_name);
                    }
                }
                Ok(())
            }
            Operation::Whiteout { directory, name } => {
                let Outcome::Created(object) = record.result() else {
                    return Err(invalid("missing whiteout object"));
                };
                self.create_whiteout(*directory, name, object)
            }
            Operation::Socket {
                directory,
                name,
                mode,
                owner,
            }
            | Operation::Fifo {
                directory,
                name,
                mode,
                owner,
            } => {
                let Outcome::Created(object) = record.result() else {
                    return Err(invalid("missing endpoint object"));
                };
                let path = self.path(*directory, name);
                if matches!(record.operation(), Operation::Fifo { .. }) {
                    create_fifo_node(&path)?;
                } else {
                    create_socket_node(&path)?;
                }
                self.guest_attrs.insert(object, (owner.0, owner.1, *mode));
                self.add_name(object, *directory, name);
                Ok(())
            }
            Operation::Symlink {
                directory,
                name,
                target,
                owner,
            } => {
                let Outcome::Created(object) = record.result() else {
                    return Err(invalid("missing symlink object"));
                };
                let path = self.path(*directory, name);
                std::os::unix::fs::symlink(target, &path)?;
                #[cfg(target_os = "linux")]
                crate::devices::virtio::fs::record_wal_special(
                    &self.directories[&1].join("upper"),
                    &path,
                    *owner,
                    0o777,
                )?;
                #[cfg(target_os = "macos")]
                guest_stat::write(&path, format!("{}:{}:0777", owner.0, owner.1).as_bytes())?;
                self.add_name(object, *directory, name);
                Ok(())
            }
            Operation::Link {
                directory,
                name,
                object,
            } => {
                let source = self
                    .file_path(*object)
                    .ok_or_else(|| invalid("missing hard link source"))?;
                if !source.symlink_metadata()?.is_file() {
                    return Err(invalid("hard link requires a regular file"));
                }
                fs::hard_link(source, self.path(*directory, name))?;
                self.add_name(*object, *directory, name);
                Ok(())
            }
            Operation::Mkdir {
                directory,
                name,
                mode,
                owner,
            } => {
                let Outcome::Created(object) = record.result() else {
                    return Err(invalid("missing mkdir object"));
                };
                if let Some(ids) = owner {
                    self.guest_attrs.insert(object, (ids.0, ids.1, *mode));
                }
                let target = self.path(*directory, name);
                fs::DirBuilder::new().mode(0o700).create(&target)?;
                self.directories.insert(object + 1, target);
                self.directory_modes
                    .insert(object + 1, Permissions::from_mode(u32::from(*mode)));
                Ok(())
            }
            Operation::Rmdir { directory, name } => {
                let Outcome::Unlinked(object) = record.result() else {
                    return Err(invalid("missing rmdir object"));
                };
                fs::remove_dir(self.path(*directory, name))?;
                self.directories.remove(&(object + 1));
                self.directory_modes.remove(&(object + 1));
                Ok(())
            }
            Operation::SetTimes {
                object,
                atime,
                mtime,
            } => {
                let path = self
                    .directories
                    .get(&(object + 1))
                    .cloned()
                    .or_else(|| self.file_path(*object))
                    .ok_or_else(|| invalid("missing timestamp target"))?;
                let times = [atime, mtime].map(|t| libc::timespec {
                    tv_sec: t.as_secs() as _,
                    tv_nsec: t.subsec_nanos() as _,
                });
                set_times(&path, times)
            }
            Operation::SetAttrs {
                object,
                uid,
                gid,
                mode,
            } => {
                self.guest_attrs.insert(*object, (*uid, *gid, *mode));
                if let Some(permissions) = self.directory_modes.get_mut(&(object + 1)) {
                    *permissions = Permissions::from_mode(u32::from(*mode & 0o3777));
                }
                Ok(())
            }
            Operation::Chmod { object, mode } => {
                if let Some(attrs) = self.guest_attrs.get_mut(object) {
                    attrs.2 = *mode;
                }
                let permissions = Permissions::from_mode(u32::from(*mode));
                if let Some(mode) = self.directory_modes.get_mut(&(object + 1)) {
                    *mode = permissions;
                } else if let Some(path) = self.file_path(*object) {
                    let kind = path.symlink_metadata()?.file_type();
                    if !kind.is_socket() && !kind.is_fifo() {
                        fs::set_permissions(path, permissions)?;
                    }
                }
                Ok(())
            }
            Operation::Unlink { directory, name } => {
                let Outcome::Unlinked(object) = record.result() else {
                    return Err(invalid("missing unlinked object"));
                };
                let target = self.path(*directory, name);
                fs::remove_file(target)?;
                self.remove_name(object, *directory, name);
                Ok(())
            }
            Operation::Rename {
                from_directory,
                from,
                to_directory,
                to,
                replace,
                whiteout,
            } => {
                let source = self.path(*from_directory, from);
                let destination = self.path(*to_directory, to);
                let Outcome::Renamed { object, replaced } = record.result() else {
                    return Err(invalid("missing renamed object"));
                };
                let is_directory = self.directories.contains_key(&(object + 1));
                match (replaced, destination.symlink_metadata()) {
                    (Some(_), Ok(attrs)) if *replace && attrs.is_dir() == is_directory => {}
                    (None, Err(error)) if error.kind() == io::ErrorKind::NotFound => {}
                    _ => return Err(invalid("rename destination differs from WAL")),
                }
                fs::rename(&source, &destination)?;
                if let Some(other) = replaced {
                    self.remove_name(other, *to_directory, to);
                    self.directories.remove(&(other + 1));
                    self.directory_modes.remove(&(other + 1));
                }
                if is_directory {
                    for location in self.directories.values_mut() {
                        if let Ok(relative) = location.strip_prefix(&source) {
                            *location = destination.join(relative);
                        }
                    }
                } else if self.names.contains_key(&object) {
                    self.remove_name(object, *from_directory, from);
                    self.add_name(object, *to_directory, to);
                }
                if let Some(id) = whiteout {
                    self.create_whiteout(*from_directory, from, *id)?;
                }
                Ok(())
            }
            Operation::Create {
                directory,
                name,
                mode,
                owner,
            } => {
                let Outcome::Created(object) = record.result() else {
                    return Err(invalid("missing new object ID"));
                };
                if let Some(ids) = owner {
                    self.guest_attrs.insert(object, (ids.0, ids.1, *mode));
                }
                let file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(u32::from(*mode))
                    .open(self.path(*directory, name))?;
                file.set_permissions(Permissions::from_mode(u32::from(*mode)))?;
                self.add_name(object, *directory, name);
                return Ok(Some(file));
            }
            Operation::BindLower { .. } => return Err(invalid("live lower outside fork redo")),
            Operation::Write { .. } | Operation::Resize { .. } | Operation::PrivateData { .. } => {
                return Err(invalid("data operation reached namespace replay"));
            }
        }?;
        Ok(None)
    }
}

const REPLAY_BUFFER: usize = 64 * 1024;
const _: () = assert!(model::wire::MAX_FRAME <= REPLAY_BUFFER);

fn read_frames(
    cursor: &mut usize,
    end: usize,
    mut read: impl FnMut(&mut [u8], usize) -> io::Result<()>,
    mut apply: impl FnMut(&[u8], usize) -> io::Result<()>,
) -> io::Result<()> {
    let mut buffer = vec![0; REPLAY_BUFFER.min(end.saturating_sub(*cursor))];
    let mut carried = 0;
    while *cursor < end {
        if end - *cursor < 8 {
            return Err(invalid("incomplete WAL header"));
        }
        let size = buffer.len().min(end - *cursor);
        read(&mut buffer[carried..size], *cursor + carried)?;
        let mut consumed = 0;
        while size - consumed >= 8 {
            let bytes = &buffer[consumed..size];
            let length = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
            if !(8..=model::wire::MAX_FRAME).contains(&length) || length > end - *cursor {
                return Err(invalid("invalid published frame length"));
            }
            if length > bytes.len() {
                break;
            }
            apply(&bytes[..length], *cursor + length)?;
            *cursor += length;
            consumed += length;
        }
        // Only a split header or payload survives the next refill.
        carried = size - consumed;
        buffer.copy_within(consumed..size, 0);
    }
    Ok(())
}

fn set_times(path: &Path, times: [libc::timespec; 2]) -> io::Result<()> {
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: the candidate path and both times remain live for this call.
    if unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            path.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn published_end(window: &File, previous: usize) -> io::Result<usize> {
    let mut bytes = [0; 8];
    window.read_exact_at(&mut bytes, 0)?;
    let end = u64::from_le_bytes(bytes);
    let len = window.metadata()?.len();
    let mapped = len
        .saturating_sub(WAL_HEADER_SIZE as u64)
        .min(WAL_MAPPED_PAYLOAD as u64);
    let cap = mapped + len.saturating_sub(WAL_WINDOW_SIZE as u64);
    if end > cap || end < previous as u64 {
        return Err(invalid("published cursor out of bounds or went backwards"));
    }
    usize::try_from(end).map_err(|_| invalid("published length overflow"))
}
