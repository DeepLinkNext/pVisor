use model::{MAX_FILE_BYTES, Namespace, Operation, Outcome, Record, wire::replay_prefix};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions, Permissions},
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};

const CAPACITY: u64 = 1024 * 1024;
const MAX_ENTRIES: usize = 4096;

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

struct Stage {
    tree: StageTree,
    view: Namespace,
}

struct StageTree {
    directories: BTreeMap<u64, PathBuf>,
    directory_modes: BTreeMap<u64, Permissions>,
    first_new_object: u64,
    names: BTreeMap<u64, BTreeSet<(u64, OsString)>>,
    writable_baseline: BTreeSet<u64>,
    files: BTreeMap<u64, File>,
    guest_attrs: BTreeMap<u64, (u32, u32, u16)>,
    new_files_only: bool,
    whiteouts: BTreeSet<u64>,
}

impl Stage {
    fn create(
        source: &Path,
        stage: &Path,
        baseline: u64,
        generation: u64,
        new_files_only: bool,
    ) -> io::Result<Self> {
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
            if !new_files_only {
                if let Some(value) = guest_stat::read(&source)? {
                    guest_stat::write(&target, &value)?;
                }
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
                } else if kind.is_file() {
                    if !new_files_only {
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
                } else {
                    return Err(invalid("unsupported baseline type"));
                }
                entries.push((directory, key.to_vec(), object));
            }
        }
        let first_new_object = entries.len() as u64 + 1;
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
                first_new_object,
                names: file_names,
                writable_baseline,
                files: BTreeMap::new(),
                guest_attrs: BTreeMap::new(),
                new_files_only,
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
        let path = CString::new(path.as_os_str().as_bytes())?;
        let mut buf = [0u8; 128];
        // SAFETY: both C strings and the bounded output buffer live across get.
        let n = unsafe {
            get(
                path.as_ptr(),
                KEY.as_ptr(),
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

    fn pin(&mut self, object: u64) -> io::Result<()> {
        if self.writable_baseline.contains(&object) && !self.files.contains_key(&object) {
            let path = self
                .file_path(object)
                .ok_or_else(|| invalid("missing baseline file"))?;
            self.files
                .insert(object, OpenOptions::new().write(true).open(path)?);
        }
        Ok(())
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
        }
    }

    fn finish_owner(&self, object: u64) -> io::Result<()> {
        let Some(&(uid, gid, mode)) = self.guest_attrs.get(&object) else {
            return Ok(());
        };
        let mode = u32::from(mode);
        let value = format!("{uid}:{gid}:0{mode:o}");
        if let Some(directory) = self.directories.get(&(object + 1)) {
            guest_stat::write(directory, value.as_bytes())?;
        } else if let Some(file) = self.file_path(object) {
            let attrs = file.symlink_metadata()?;
            if !attrs.is_file() {
                return Err(invalid("ownership requires a regular file"));
            }
            let native = attrs.mode() & 0o7777;
            if native & 0o200 == 0 {
                fs::set_permissions(&file, Permissions::from_mode(0o600))?;
            }
            guest_stat::write(&file, value.as_bytes())?;
            let final_mode = mode & 0o1777;
            if native & 0o200 == 0 || native != final_mode {
                fs::set_permissions(file, Permissions::from_mode(final_mode))?;
            }
        }
        Ok(())
    }

    fn apply(&mut self, record: &Record) -> io::Result<()> {
        if self.new_files_only {
            let supported = match record.result() {
                Outcome::Unlinked(object) => object >= self.first_new_object,
                Outcome::Renamed { object, replaced } => {
                    object >= self.first_new_object
                        && replaced.is_none_or(|other| other >= self.first_new_object)
                }
                _ => {
                    !matches!(record.operation(), Operation::SetAttrs { object, .. } | Operation::Chmod { object, .. } | Operation::Link { object, .. } if *object < self.first_new_object)
                }
            };
            if !supported {
                return Err(invalid(
                    "new-files-only stage cannot mutate a baseline object",
                ));
            }
        }
        match record.operation() {
            Operation::DirectoryXattr { directory, .. } => {
                if self.new_files_only && directory.saturating_sub(1) < self.first_new_object {
                    return Err(invalid(
                        "new-files-only stage cannot change baseline attributes",
                    ));
                }
                Ok(())
            }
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
                let target = self.path(*directory, name);
                let file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&target)?;
                guest_stat::write_named(&target, c"user.pvisor.virtual_node", b"c:0:0")?;
                file.set_permissions(Permissions::from_mode(0o000))?;
                let Outcome::Created(object) = record.result() else {
                    return Err(invalid("missing whiteout object"));
                };
                self.whiteouts.insert(object);
                self.add_name(object, *directory, name);
                Ok(())
            }
            Operation::Symlink {
                directory,
                name,
                target,
            } => std::os::unix::fs::symlink(target, self.path(*directory, name)),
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
                    return Ok(());
                }
                self.pin(*object)?;
                if let Some(file) = self.files.get(object) {
                    file.set_permissions(permissions)?;
                } else if let Some(path) = self.file_path(*object) {
                    fs::set_permissions(path, permissions)?;
                }
                Ok(())
            }
            Operation::Unlink { directory, name } => {
                let Outcome::Unlinked(object) = record.result() else {
                    return Err(invalid("missing unlinked object"));
                };
                let target = self.path(*directory, name);
                self.pin(object)?;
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
                if let Some(other) = replaced {
                    self.pin(other)?;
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
                self.files.insert(object, file);
                self.add_name(object, *directory, name);
                Ok(())
            }
            Operation::Write {
                object,
                offset,
                data,
            } => {
                self.pin(*object)?;
                self.files
                    .get(object)
                    .ok_or_else(|| invalid("unknown writable object"))?
                    .write_all_at(data, *offset)
            }
            Operation::Resize { object, size } => {
                self.pin(*object)?;
                self.files
                    .get(object)
                    .ok_or_else(|| invalid("unknown writable object"))?
                    .set_len(*size)
            }
        }
    }
}

#[allow(
    dead_code,
    reason = "The standalone WAL receiver includes the one-shot replay path."
)]
impl Stage {
    fn apply_prefix(
        &mut self,
        prefix: &[u8],
        cursor: &mut usize,
        expected: Option<usize>,
    ) -> io::Result<()> {
        let first = self.view.records().len();
        replay_prefix(&mut self.view, prefix, cursor)
            .map_err(|error| invalid(format!("WAL: {error:?}")))?;
        if expected.is_some_and(|count| self.view.record_count() > count) {
            return Err(invalid("unexpected extra transactions"));
        }
        for record in &self.view.records()[first..] {
            self.tree.apply(record)?;
        }
        self.view.discard_records();
        Ok(())
    }

    fn prepare_root_upper(&self, tree: &Path) -> io::Result<()> {
        let upper = tree.join("upper");
        let work = tree.join("work");
        if self.tree.directories.get(&2) != Some(&upper)
            || self.tree.directories.get(&3) != Some(&work)
        {
            return Err(invalid(
                "rootfs WAL requires the original upper and work directories",
            ));
        }
        for dir in self
            .tree
            .directories
            .values()
            .filter(|dir| dir.starts_with(&upper))
        {
            for entry in fs::read_dir(dir)? {
                let name = entry?.file_name();
                if name.as_bytes().starts_with(b".wh.")
                    || cfg!(target_os = "macos")
                        && name
                            .as_bytes()
                            .get(..4)
                            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b".wh."))
                {
                    return Err(invalid("reserved overlay name in rootfs WAL"));
                }
            }
        }
        for (id, dir) in &self.tree.directories {
            if dir.starts_with(&upper)
                && self
                    .view
                    .directory_xattrs(*id)
                    .any(|(name, value)| name == b"user.overlay.opaque" && value == b"y")
            {
                File::create_new(dir.join(".wh..wh..opq"))?;
            }
        }
        for object in &self.tree.whiteouts {
            let Some(path) = self.tree.file_path(*object) else {
                continue;
            };
            if !path.starts_with(&upper) {
                continue;
            }
            let mut marker = OsString::from(".wh.");
            marker.push(
                path.file_name()
                    .ok_or_else(|| invalid("missing whiteout name"))?,
            );
            if marker == ".wh..pvisor-root-metadata" {
                return Err(invalid("whiteout conflicts with root metadata marker"));
            }
            fs::File::create_new(path.with_file_name(marker))?;
            fs::remove_file(path)?;
        }
        Ok(())
    }

    fn finish(self, cursor: usize) -> io::Result<(usize, usize)> {
        for &object in self.tree.guest_attrs.keys() {
            self.tree.finish_owner(object)?;
        }
        // A read-only parent must remain traversable until its children are finalized.
        let mut directories: Vec<_> = self.tree.directories.into_iter().collect();
        directories.sort_unstable_by_key(|(_, path)| core::cmp::Reverse(path.components().count()));
        for (id, path) in directories {
            for (name, value) in self.view.directory_xattrs(id) {
                guest_stat::write_named(&path, &std::ffi::CString::new(name)?, value)?;
            }
            fs::set_permissions(path, self.tree.directory_modes[&id].clone())?;
        }
        Ok((self.view.record_count(), cursor))
    }

    fn replay_frames(
        &mut self,
        cursor: &mut usize,
        end: usize,
        expected: Option<usize>,
        mut read: impl FnMut(&mut [u8], usize) -> io::Result<()>,
    ) -> io::Result<()> {
        read_frames(cursor, end, &mut read, |frame| {
            self.apply_prefix(frame, &mut 0, expected)
        })
    }
}

fn read_frames(
    cursor: &mut usize,
    end: usize,
    mut read: impl FnMut(&mut [u8], usize) -> io::Result<()>,
    mut apply: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut frame = Vec::new();
    while *cursor < end {
        if end - *cursor < 8 {
            return Err(invalid("incomplete WAL header"));
        }
        let offset = *cursor;
        let mut head = [0; 8];
        read(&mut head, offset)?;
        let length = u32::from_le_bytes(head[4..].try_into().unwrap()) as usize;
        if !(8..=model::wire::MAX_FRAME).contains(&length) || length > end - *cursor {
            return Err(invalid("invalid published frame length"));
        }
        frame.resize(length, 0);
        frame[..8].copy_from_slice(&head);
        read(&mut frame[8..], offset + 8)?;
        apply(&frame)?;
        *cursor += length;
    }
    Ok(())
}

fn published_end(window: &File, previous: usize, streaming: bool) -> io::Result<usize> {
    let mut bytes = [0; 8];
    window.read_exact_at(&mut bytes, 0)?;
    let end = u64::from_le_bytes(bytes);
    let cap = if streaming {
        window.metadata()?.len().saturating_sub(4096)
    } else {
        CAPACITY
    };
    if end > cap || end < previous as u64 {
        return Err(invalid("published cursor out of bounds or went backwards"));
    }
    usize::try_from(end).map_err(|_| invalid("published length overflow"))
}
