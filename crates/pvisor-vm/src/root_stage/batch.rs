//! A private materialization can be advanced only while its upper is off the published path.
use super::*;

pub(super) struct Replica {
    scratch: tempfile::TempDir,
    stage: Stage,
    end: usize,
    parents: BTreeMap<u64, u64>,
    markers: BTreeMap<u64, BTreeMap<OsString, u64>>,
    opaque_markers: BTreeSet<u64>,
    reserved: BTreeSet<(u64, OsString)>,
}

#[derive(Default)]
struct Changes {
    // A descriptor never crosses publication of its private upper.
    writable: Option<(u64, File)>,
    dirs: BTreeSet<u64>,
    owners: BTreeSet<u64>,
    whiteouts: BTreeSet<u64>,
}

fn reserved(name: &OsStr) -> bool {
    let prefix = name.as_bytes().get(..4);
    prefix == Some(b".wh.")
        || cfg!(target_os = "macos") && prefix.is_some_and(|p| p.eq_ignore_ascii_case(b".wh."))
}

fn marker(name: &OsStr) -> OsString {
    let mut path = OsString::from(".wh.");
    path.push(name);
    path
}

impl Replica {
    pub(super) fn new(root: &ReplicaTemplate) -> io::Result<Self> {
        let scratch = tempfile::tempdir_in(root.scratch.path())?;
        let mut stage = Stage::create(
            &root.scratch.path().join("wal"),
            &scratch.path().join("tree"),
            root.baseline,
            root.generation,
            false,
        )?;
        if let Some(spec) = &root.mask {
            stage
                .view
                .set_root_masks(spec)
                .map_err(|_| invalid("invalid root exclusions"))?;
        }
        // Root batches reopen live names on demand. The model disallows relinking dead objects.
        stage.tree.writable_baseline.clear();
        let dirs = &stage.tree.directories;
        let ids: BTreeMap<_, _> = dirs
            .iter()
            .map(|(&id, path)| (path.as_path(), id))
            .collect();
        let parents = dirs
            .iter()
            .filter_map(|(&id, path)| Some((id, *ids.get(path.parent()?)?)))
            .collect();
        let reserved = dirs
            .iter()
            .flat_map(|(&dir, _)| {
                stage.view.entries(dir).filter_map(move |(name, _)| {
                    let name = OsStr::from_bytes(name);
                    reserved(name).then(|| (dir, name.to_owned()))
                })
            })
            .collect();
        Ok(Self {
            scratch,
            stage,
            end: 0,
            parents,
            markers: Default::default(),
            opaque_markers: Default::default(),
            reserved,
        })
    }

    pub(super) fn upper(&self) -> PathBuf {
        self.scratch.path().join("tree/upper")
    }

    pub(super) fn apply_batch(
        &mut self,
        end: usize,
        mapped: &[u8],
        window: &File,
    ) -> io::Result<()> {
        self.advance(end, |buf, offset| {
            let copied = buf.len().min(mapped.len().saturating_sub(offset));
            if copied > 0 {
                buf[..copied].copy_from_slice(&mapped[offset..offset + copied]);
            }
            window.read_exact_at(&mut buf[copied..], 4096 + (offset + copied) as u64)
        })
    }

    pub(super) fn advance(
        &mut self,
        end: usize,
        read: impl FnMut(&mut [u8], usize) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut changes = Changes::default();
        if self.end == 0 {
            changes
                .dirs
                .extend(self.stage.tree.directories.keys().copied());
        }
        let mut cursor = self.end;
        read_frames(&mut cursor, end, read, |frame| {
            replay_prefix(&mut self.stage.view, frame, &mut 0)
                .map_err(|err| invalid(format!("WAL: {err:?}")))?;
            let record = self
                .stage
                .view
                .records()
                .last()
                .ok_or_else(|| invalid("missing WAL record"))?
                .clone();
            self.stage.view.discard_records();
            self.apply(&record, &mut changes)
        })?;
        self.finish(changes)?;
        self.end = end;
        Ok(())
    }

    fn open_dir(&self, dir: u64, changes: &mut Changes) -> io::Result<()> {
        let mut chain = Vec::new();
        let mut id = dir;
        while changes.dirs.insert(id) {
            chain.push(id);
            let Some(&parent) = self.parents.get(&id) else {
                break;
            };
            id = parent;
        }
        for id in chain.into_iter().rev() {
            if self.stage.tree.directory_modes[&id].mode() & 0o700 != 0o700 {
                fs::set_permissions(
                    &self.stage.tree.directories[&id],
                    Permissions::from_mode(0o700),
                )?;
            }
        }
        Ok(())
    }

    fn open_object(&self, id: u64, changes: &mut Changes) -> io::Result<()> {
        if self.stage.tree.directories.contains_key(&(id + 1)) {
            self.open_dir(id + 1, changes)?;
        } else if let Some((dir, _)) = self
            .stage
            .tree
            .names
            .get(&id)
            .and_then(|names| names.first())
        {
            self.open_dir(*dir, changes)?;
        }
        Ok(())
    }

    fn unmark_opaque(&mut self, dir: u64, changes: &mut Changes) -> io::Result<()> {
        self.open_dir(dir, changes)?;
        if self.opaque_markers.remove(&dir) {
            fs::remove_file(self.stage.tree.directories[&dir].join(".wh..wh..opq"))?;
        }
        Ok(())
    }

    fn entry(&mut self, dir: u64, bytes: &[u8], changes: &mut Changes) -> io::Result<()> {
        self.open_dir(dir, changes)?;
        let name = OsStr::from_bytes(bytes);
        if reserved(name) {
            self.reserved.insert((dir, name.to_owned()));
            self.unmark_opaque(dir, changes)?;
        }
        let Some(markers) = self.markers.get_mut(&dir) else {
            return Ok(());
        };
        // A literal .wh.* can temporarily occupy the encoded name during the batch.
        let names = if reserved(name) {
            markers.keys().cloned().collect()
        } else {
            vec![name.to_owned()]
        };
        let path = &self.stage.tree.directories[&dir];
        for name in names {
            if let Some(id) = markers.remove(&name) {
                fs::rename(path.join(marker(&name)), path.join(name))?;
                changes.whiteouts.insert(id);
            }
        }
        Ok(())
    }

    fn apply(&mut self, record: &Record, changes: &mut Changes) -> io::Result<()> {
        use Operation::*;
        match record.operation() {
            Write { object, .. } | Resize { object, .. } => {
                if changes.writable.as_ref().map(|(id, _)| id) != Some(object) {
                    self.open_object(*object, changes)?;
                    let Some(path) = self.stage.tree.file_path(*object) else {
                        return Ok(());
                    };
                    let perms = path.symlink_metadata()?.permissions();
                    if perms.mode() & 0o200 == 0 {
                        fs::set_permissions(&path, Permissions::from_mode(0o600))?;
                    }
                    let file = OpenOptions::new()
                        .write(true)
                        .custom_flags(libc::O_NOFOLLOW)
                        .open(path)?;
                    if perms.mode() & 0o200 == 0 {
                        file.set_permissions(perms)?;
                    }
                    changes.writable = Some((*object, file));
                }
                let (_, file) = changes.writable.as_ref().unwrap();
                return match record.operation() {
                    Write { offset, data, .. } => file.write_all_at(data, *offset),
                    Resize { size, .. } => file.set_len(*size),
                    _ => unreachable!(),
                };
            }
            DirectoryXattr {
                directory,
                name,
                value,
            } => {
                self.unmark_opaque(*directory, changes)?;
                let key = std::ffi::CString::new(name.as_slice())?;
                let path = &self.stage.tree.directories[directory];
                if let Some(value) = value {
                    guest_stat::write_named(path, &key, value)?;
                } else {
                    remove_xattr(path, &key)?;
                }
            }
            Chmod { object, .. } | SetAttrs { object, .. } => {
                self.open_object(*object, changes)?;
                changes.owners.insert(*object);
            }
            Rename {
                from_directory,
                from,
                to_directory,
                to,
                ..
            }
            | Exchange {
                from_directory,
                from,
                to_directory,
                to,
            } => {
                self.entry(*from_directory, from, changes)?;
                self.entry(*to_directory, to, changes)?;
                // A cross-parent directory move also changes its ".." entry.
                if from_directory != to_directory {
                    let Outcome::Renamed { object, replaced } = record.result() else {
                        return Err(invalid("missing directory move endpoints"));
                    };
                    for id in Some(object).into_iter().chain(replaced) {
                        if self.stage.tree.directories.contains_key(&(id + 1)) {
                            self.open_dir(id + 1, changes)?;
                        }
                    }
                }
            }
            Link {
                directory,
                name,
                object,
            } => {
                self.open_object(*object, changes)?;
                self.entry(*directory, name, changes)?;
            }
            Create {
                directory, name, ..
            }
            | Mkdir {
                directory, name, ..
            }
            | Whiteout { directory, name }
            | Symlink {
                directory, name, ..
            }
            | Unlink { directory, name }
            | Rmdir { directory, name } => {
                self.entry(*directory, name, changes)?;
            }
        }
        let removed = match record.result() {
            Outcome::Unlinked(id) => Some(id),
            Outcome::Renamed { replaced, .. } if !matches!(record.operation(), Exchange { .. }) => {
                replaced
            }
            _ => None,
        };
        if let Some(id) = removed.filter(|id| self.stage.tree.directories.contains_key(&(id + 1))) {
            self.unmark_opaque(id + 1, changes)?;
            self.parents.remove(&(id + 1));
        }
        self.stage.tree.apply(record)?;
        if let Some(id) = removed {
            if changes.writable.as_ref().is_some_and(|(key, _)| *key == id)
                && self.stage.tree.file_path(id).is_none()
            {
                changes.writable = None;
            }
        }
        match (record.operation(), record.result()) {
            (Mkdir { directory, .. }, Outcome::Created(id)) => {
                self.parents.insert(id + 1, *directory);
                changes.dirs.insert(id + 1);
                changes.owners.insert(id);
            }
            (Create { .. }, Outcome::Created(id)) => {
                changes.writable = self.stage.tree.files.remove(&id).map(|file| (id, file));
                changes.owners.insert(id);
            }
            (Whiteout { .. }, Outcome::Created(id)) => {
                changes.whiteouts.insert(id);
            }
            (
                Rename {
                    from_directory,
                    to_directory,
                    ..
                },
                Outcome::Renamed { object, .. },
            ) => {
                self.moved(object, *from_directory, *to_directory, changes)?;
            }
            (
                Exchange {
                    from_directory,
                    to_directory,
                    ..
                },
                Outcome::Renamed {
                    object,
                    replaced: Some(other),
                },
            ) => {
                self.moved(object, *from_directory, *to_directory, changes)?;
                self.moved(other, *to_directory, *from_directory, changes)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn moved(
        &mut self,
        object: u64,
        from: u64,
        parent: u64,
        changes: &mut Changes,
    ) -> io::Result<()> {
        if self.stage.tree.directories.contains_key(&(object + 1)) {
            self.parents.insert(object + 1, parent);
            let tree = &self.stage.tree;
            let upper = self.upper();
            if tree.directories[&from].starts_with(&upper)
                != tree.directories[&parent].starts_with(&upper)
            {
                let moved = &tree.directories[&(object + 1)];
                let dirs: Vec<_> = tree
                    .directories
                    .iter()
                    .filter_map(|(&dir, path)| path.starts_with(moved).then_some(dir))
                    .collect();
                for dir in dirs {
                    self.unmark_opaque(dir, changes)?;
                    if let Some(markers) = self.markers.remove(&dir) {
                        let path = &self.stage.tree.directories[&dir];
                        for (name, id) in markers {
                            fs::rename(path.join(marker(&name)), path.join(name))?;
                            changes.whiteouts.insert(id);
                        }
                    }
                    changes
                        .whiteouts
                        .extend(self.stage.view.entries(dir).filter_map(|(_, id)| {
                            self.stage.tree.whiteouts.contains(&id).then_some(id)
                        }));
                }
            }
        } else if self.stage.tree.whiteouts.contains(&object) {
            changes.whiteouts.insert(object);
        }
        Ok(())
    }

    fn finish(&mut self, mut changes: Changes) -> io::Result<()> {
        let upper = self.upper();
        let tree = &self.stage.tree;
        if tree.directories.get(&2) != Some(&upper)
            || tree.directories.get(&3) != Some(&self.scratch.path().join("tree/work"))
        {
            return Err(invalid("rootfs WAL moved its backing directories"));
        }
        self.reserved.retain(|(dir, name)| {
            tree.directories.contains_key(dir)
                && self
                    .stage
                    .view
                    .lookup(*dir, name.as_bytes())
                    .ok()
                    .flatten()
                    .is_some()
        });
        if self
            .reserved
            .iter()
            .any(|(dir, _)| tree.directories[dir].starts_with(&upper))
        {
            return Err(invalid("reserved overlay name in rootfs WAL"));
        }
        for object in std::mem::take(&mut changes.whiteouts) {
            let Some((dir, name)) = tree.names.get(&object).and_then(|names| names.first()) else {
                continue;
            };
            let dir_path = &tree.directories[dir];
            if !dir_path.starts_with(&upper) {
                continue;
            }
            let marker = marker(name);
            if marker == ".wh..pvisor-root-metadata" {
                return Err(invalid("whiteout conflicts with root metadata marker"));
            }
            File::create_new(dir_path.join(marker))?;
            fs::remove_file(dir_path.join(name))?;
            self.markers
                .entry(*dir)
                .or_default()
                .insert(name.clone(), object);
        }
        for object in std::mem::take(&mut changes.owners) {
            self.open_object(object, &mut changes)?;
            tree.finish_owner(object)?;
        }
        let mut dirs: Vec<_> = changes
            .dirs
            .into_iter()
            .filter_map(|id| Some((id, tree.directories.get(&id)?)))
            .collect();
        dirs.sort_unstable_by_key(|(_, path)| core::cmp::Reverse(path.components().count()));
        for (id, path) in dirs {
            if path.starts_with(&upper)
                && self
                    .stage
                    .view
                    .directory_xattrs(id)
                    .any(|(k, v)| k == b"user.overlay.opaque" && v == b"y")
                && self.opaque_markers.insert(id)
            {
                File::create_new(path.join(".wh..wh..opq"))?;
            }
            fs::set_permissions(path, tree.directory_modes[&id].clone())?;
        }
        Ok(())
    }
}

fn remove_xattr(path: &Path, key: &std::ffi::CStr) -> io::Result<()> {
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // Both C strings live across the no-follow removal on the private directory.
    #[cfg(target_os = "linux")]
    let rc = unsafe { libc::lremovexattr(path.as_ptr(), key.as_ptr()) };
    #[cfg(target_os = "macos")]
    let rc = unsafe { libc::removexattr(path.as_ptr(), key.as_ptr(), libc::XATTR_NOFOLLOW) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
