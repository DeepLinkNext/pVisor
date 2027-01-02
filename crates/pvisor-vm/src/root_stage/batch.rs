//! A private materialization can be advanced only while its upper is off the published path.
use super::*;
use std::collections::VecDeque;

#[path = "checkpoint.rs"]
mod checkpoint;
#[cfg(test)]
#[path = "handoff.rs"]
pub(super) mod handoff;
#[path = "shared_checkpoint.rs"]
mod shared_checkpoint;
pub(super) use shared_checkpoint::Checkpoint;

pub(super) enum Versions<'a> {
    None,
    Capture(&'a mut BTreeSet<u64>),
    Refresh(&'a shared_checkpoint::Links),
}

const MAX_REPLAY_FILES: usize = 8;
const MAX_WRITE_BYTES: usize = 64 * 1024;
// Bound deferred sparse writes while keeping their footprint proportional to
// the data received rather than to the holes between writes.
const MAX_PENDING_BYTES: usize = 4 * 1024 * 1024;
const MAX_PENDING_EXTENTS: usize = 128 * 1024;
const _: () = assert!(model::CHUNK_BYTES <= MAX_WRITE_BYTES);

#[derive(Clone, Copy)]
struct PendingExtent {
    offset: u64,
    len: usize,
}

struct ReplayFile {
    file: File,
    data: Vec<u8>,
    extents: Vec<PendingExtent>,
}

impl ReplayFile {
    fn new(file: File) -> Self {
        Self {
            file,
            data: Vec::new(),
            extents: Vec::new(),
        }
    }

    fn write(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        if bytes.len() > MAX_PENDING_BYTES {
            self.flush()?;
            return self.file.write_all_at(bytes, offset);
        }
        let can_merge = self.extents.last().is_some_and(|last| {
            last.offset.checked_add(last.len as u64) == Some(offset)
                && last.len.saturating_add(bytes.len()) <= MAX_WRITE_BYTES
        });
        let over_bytes = self.data.len().saturating_add(bytes.len()) > MAX_PENDING_BYTES;
        let over_extents = !can_merge && self.extents.len() >= MAX_PENDING_EXTENTS;
        if over_bytes || over_extents {
            self.flush()?;
        }
        let merged = self.extents.last_mut().filter(|last| {
            last.offset.checked_add(last.len as u64) == Some(offset)
                && last.len.saturating_add(bytes.len()) <= MAX_WRITE_BYTES
        });
        if let Some(last) = merged {
            last.len += bytes.len();
        } else {
            self.extents.push(PendingExtent {
                offset,
                len: bytes.len(),
            });
        }
        self.data.extend_from_slice(bytes);
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.data.is_empty() {
            return Ok(());
        }
        let mut start = 0;
        let mut run_start = 0;
        let mut run_offset = 0;
        let mut run_len = 0;
        for extent in &self.extents {
            let extent_start = start;
            start += extent.len;
            if run_len != 0 && run_offset + run_len as u64 == extent.offset {
                run_len += extent.len;
                continue;
            }
            if run_len != 0 {
                self.file
                    .write_all_at(&self.data[run_start..run_start + run_len], run_offset)?;
            }
            run_start = extent_start;
            run_offset = extent.offset;
            run_len = extent.len;
        }
        if run_len != 0 {
            self.file
                .write_all_at(&self.data[run_start..run_start + run_len], run_offset)?;
        }
        self.data.clear();
        self.extents.clear();
        Ok(())
    }
}

pub(super) struct Replica {
    // None until this replica has completed its first full tree flush.
    pub(super) dirty_dirs: Option<BTreeSet<u64>>,
    shared: BTreeMap<u64, Arc<shared_checkpoint::SharedFile>>,
    scratch: tempfile::TempDir,
    stage: Stage,
    pub(super) end: usize,
    parents: BTreeMap<u64, u64>,
    markers: BTreeMap<u64, BTreeMap<OsString, u64>>,
    opaque_markers: BTreeSet<u64>,
    reserved: BTreeSet<(u64, OsString)>,
}

#[derive(Default)]
struct Changes {
    // Descriptors and pending bytes are scoped to this private batch.
    writable: VecDeque<(u64, ReplayFile)>,
    dirs: BTreeSet<u64>,
    owners: BTreeSet<u64>,
    whiteouts: BTreeSet<u64>,
}

impl Changes {
    fn cache_file(&mut self, id: u64, file: File) -> io::Result<&mut ReplayFile> {
        if self.writable.len() == MAX_REPLAY_FILES {
            let (_, mut evicted) = self.writable.pop_front().unwrap();
            evicted.flush()?;
        }
        self.writable.push_back((id, ReplayFile::new(file)));
        Ok(&mut self.writable.back_mut().unwrap().1)
    }

    fn flush_writes(&mut self) -> io::Result<()> {
        for (_, file) in &mut self.writable {
            file.flush()?;
        }
        Ok(())
    }
}

impl Replica {
    pub(super) fn new(root: &ReplicaTemplate) -> io::Result<Self> {
        if let Some(checkpoint) = root.checkpoint.get() {
            return checkpoint.materialize(root);
        }
        let scratch = tempfile::tempdir_in(root.scratch.path())?;
        let mut stage = Stage::create(
            &root
                .fork_root
                .as_deref()
                .unwrap_or(root.scratch.path())
                .join("wal"),
            &scratch.path().join("tree"),
            root.baseline,
            root.generation,
        )?;
        if let Some(spec) = &root.mask {
            stage
                .view
                .set_root_masks(spec)
                .map_err(|_| invalid("invalid root exclusions"))?;
        }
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
                    reserved_overlay_name(name).then(|| (dir, name.to_owned()))
                })
            })
            .collect();
        Ok(Self {
            dirty_dirs: None,
            scratch,
            stage,
            shared: Default::default(),
            end: 0,
            parents,
            markers: Default::default(),
            opaque_markers: Default::default(),
            reserved,
        })
    }

    pub(super) fn sync_dirs(&self) -> impl Iterator<Item = &PathBuf> {
        // Only upper is exchanged. moved() visits every descendant when
        // a directory crosses from private overlay work into upper.
        let upper = self.upper();
        self.stage
            .tree
            .directories
            .iter()
            .filter_map(move |(id, path)| {
                (path.starts_with(&upper)
                    && self
                        .dirty_dirs
                        .as_ref()
                        .is_none_or(|dirty| dirty.contains(id)))
                .then_some(path)
            })
    }

    pub(super) fn upper(&self) -> PathBuf {
        self.scratch.path().join("tree/upper")
    }

    pub(super) fn shared_objects(&self) -> usize {
        self.shared.len()
    }

    pub(super) fn apply_batch(
        &mut self,
        end: usize,
        accepted_end: usize,
        mapped: &[u8],
        window: &File,
        root: &ReplicaTemplate,
        versions: Versions<'_>,
    ) -> io::Result<()> {
        if let Some(checkpoint) = root.checkpoint.get() {
            if self.end < checkpoint.end() || end < self.end {
                return Err(invalid("cannot replay a checkpointed WAL prefix"));
            }
            if self.end == end {
                return Ok(());
            }
        }
        let count = cfg!(test) || crate::startup_profile::enabled();
        self.advance(end, accepted_end, versions, |buf, offset| {
            if count {
                root.replay_bytes
                    .fetch_add(buf.len(), std::sync::atomic::Ordering::Relaxed);
            }
            let copied = buf.len().min(mapped.len().saturating_sub(offset));
            if copied > 0 {
                buf[..copied].copy_from_slice(&mapped[offset..offset + copied]);
            }
            root.read_wal(window, (offset + copied) as u64, &mut buf[copied..])
        })
    }

    pub(super) fn advance(
        &mut self,
        end: usize,
        accepted_end: usize,
        mut versions: Versions<'_>,
        read: impl FnMut(&mut [u8], usize) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut changes = Changes::default();
        if self.end == 0 {
            changes
                .dirs
                .extend(self.stage.tree.directories.keys().copied());
        }
        let mut cursor = self.end;
        read_frames(&mut cursor, end, read, |frame, next| {
            let result = if next <= accepted_end {
                model::wire::replay_verified_frame(&mut self.stage.view, frame)
            } else {
                replay_prefix(&mut self.stage.view, frame, &mut 0)
            };
            result.map_err(|err| invalid(format!("WAL: {err:?}")))?;
            let record = self
                .stage
                .view
                .drain_records()
                .next()
                .ok_or_else(|| invalid("missing WAL record"))?;
            // Both views consume every frame. Only the spare's physical
            // writes can be replaced by the final inode from this batch.
            match (&mut versions, record.operation()) {
                (Versions::Capture(ids), Operation::Create { .. }) => {
                    if let Outcome::Created(id) = record.result() {
                        ids.insert(id);
                    }
                }
                (
                    Versions::Capture(ids),
                    Operation::Write { object, .. } | Operation::Resize { object, .. },
                ) => {
                    // First copy-up only. Repeatedly edited files should not
                    // require another full ext4 copy for every small write.
                    if self.shared.get(object).is_some_and(|pin| !pin.local) {
                        ids.insert(*object);
                    }
                }
                (
                    Versions::Refresh(links),
                    Operation::Write { object, .. } | Operation::Resize { object, .. },
                ) if links.contains(*object) => return Ok(()),
                _ => {}
            }
            self.apply(&record, &mut changes)
        })?;
        changes.flush_writes()?;
        self.finish(changes, versions)?;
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

    fn writable<'a>(
        &self,
        object: u64,
        changes: &'a mut Changes,
    ) -> io::Result<&'a mut ReplayFile> {
        if let Some(index) = changes.writable.iter().position(|(id, _)| *id == object) {
            let entry = changes.writable.remove(index).unwrap();
            changes.writable.push_back(entry);
            return Ok(&mut changes.writable.back_mut().unwrap().1);
        }
        self.open_object(object, changes)?;
        let path = self
            .stage
            .tree
            .file_path(object)
            .ok_or_else(|| invalid(format!("missing replay path for WAL object {object}")))?;
        let perms = path.symlink_metadata()?.permissions();
        let readonly = perms.mode() & 0o200 == 0;
        if readonly {
            fs::set_permissions(&path, Permissions::from_mode(0o600))?;
        }
        let file = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        if readonly {
            file.set_permissions(perms)?;
        }
        changes.cache_file(object, file)
    }

    fn unmark_opaque(&mut self, dir: u64, changes: &mut Changes) -> io::Result<()> {
        self.open_dir(dir, changes)?;
        if self.opaque_markers.remove(&dir) {
            fs::remove_file(self.stage.tree.directories[&dir].join(OPAQUE_MARKER))?;
        }
        Ok(())
    }

    fn entry(&mut self, dir: u64, bytes: &[u8], changes: &mut Changes) -> io::Result<()> {
        self.open_dir(dir, changes)?;
        let name = OsStr::from_bytes(bytes);
        let reserved = reserved_overlay_name(name);
        if reserved {
            self.reserved.insert((dir, name.to_owned()));
            self.unmark_opaque(dir, changes)?;
        }
        let Some(markers) = self.markers.get_mut(&dir) else {
            return Ok(());
        };
        // A literal .wh.* can temporarily occupy the encoded name during the batch.
        let names = if reserved {
            markers.keys().cloned().collect()
        } else {
            vec![name.to_owned()]
        };
        let path = &self.stage.tree.directories[&dir];
        for name in names {
            if let Some(id) = markers.remove(&name) {
                fs::rename(path.join(whiteout_marker(&name)), path.join(name))?;
                changes.whiteouts.insert(id);
            }
        }
        Ok(())
    }

    fn apply(&mut self, record: &Record, changes: &mut Changes) -> io::Result<()> {
        use Operation::*;
        match record.operation() {
            PrivateData { .. } => return Ok(()),
            Write { object, .. }
            | Resize { object, .. }
            | Chmod { object, .. }
            | SetAttrs { object, .. }
            | FileXattr { object, .. }
            | SetTimes { object, .. } => {
                // The descriptor used for a write may refer to a work alias
                // even though the same inode is visible through upper.
                if let Some(dirty) = &mut self.dirty_dirs {
                    if let Some(names) = self
                        .stage
                        .tree
                        .names
                        .get(object)
                        .filter(|names| names.len() > 1)
                    {
                        dirty.extend(names.iter().map(|(dir, _)| *dir));
                    }
                }
                let copied = self.make_private(*object, changes)?;
                // A new copy already has the post-replay attributes from the view.
                if copied && matches!(record.operation(), FileXattr { .. }) {
                    return Ok(());
                }
            }
            _ => {}
        }
        if let Write {
            object,
            offset,
            data,
        } = record.operation()
        {
            return self.writable(*object, changes)?.write(*offset, data);
        }
        // Descriptors follow the inode across links and renames. Keep bytes
        // private until eviction or batch end; last-name removal drops them.
        match record.operation() {
            Write { .. } | PrivateData { .. } => unreachable!(),
            Resize { object, size } => {
                let pending = self.writable(*object, changes)?;
                pending.flush()?;
                return pending.file.set_len(*size);
            }
            FileXattr {
                object,
                name,
                value,
            } => {
                self.open_object(*object, changes)?;
                let path = self
                    .stage
                    .tree
                    .file_path(*object)
                    .ok_or_else(|| invalid("missing file xattr target"))?;
                let key = std::ffi::CString::new(name.as_slice())?;
                if let Some(value) = value {
                    guest_stat::write_named(&path, &key, value)?;
                } else {
                    remove_xattr(&path, &key)?;
                }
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
            SetTimes { object, .. } => {
                // A delayed write must not overwrite an explicit mtime.
                if let Some((_, pending)) = changes.writable.iter_mut().find(|(id, _)| id == object)
                {
                    pending.flush()?;
                }
                self.open_object(*object, changes)?;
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
            | Socket {
                directory, name, ..
            }
            | Fifo {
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
        let created = self.stage.tree.apply(record)?;
        if let Some(id) = removed.filter(|id| !self.stage.tree.names.contains_key(id)) {
            self.shared.remove(&id);
            changes.writable.retain(|(key, _)| *key != id);
            self.stage.tree.guest_attrs.remove(&id);
            self.stage.tree.whiteouts.remove(&id);
        }
        match (record.operation(), record.result()) {
            (Mkdir { directory, .. }, Outcome::Created(id)) => {
                self.parents.insert(id + 1, *directory);
                changes.dirs.insert(id + 1);
                changes.owners.insert(id);
            }
            (Create { .. } | Socket { .. } | Fifo { .. }, Outcome::Created(id)) => {
                if let Some(file) = created {
                    changes.cache_file(id, file)?;
                }
                changes.owners.insert(id);
            }
            (Whiteout { .. }, Outcome::Created(id)) => {
                changes.whiteouts.insert(id);
            }
            (
                Rename {
                    from_directory,
                    to_directory,
                    whiteout,
                    ..
                },
                Outcome::Renamed { object, .. },
            ) => {
                if let Some(id) = whiteout {
                    changes.whiteouts.insert(*id);
                }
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
                            fs::rename(path.join(whiteout_marker(&name)), path.join(name))?;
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

    fn finish(&mut self, mut changes: Changes, versions: Versions<'_>) -> io::Result<()> {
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
            materialize_whiteout(&dir_path.join(name))?;
            self.markers
                .entry(*dir)
                .or_default()
                .insert(name.clone(), object);
        }
        for object in std::mem::take(&mut changes.owners) {
            self.open_object(object, &mut changes)?;
            tree.finish_owner(object)?;
        }
        if let Versions::Refresh(links) = versions {
            self.install_versions(links, &mut changes)?;
        }
        let tree = &self.stage.tree;
        // Include refresh work when the spare becomes the next candidate.
        if let Some(dirty) = &mut self.dirty_dirs {
            dirty.extend(&changes.dirs);
            if dirty.len() > MAX_ENTRIES {
                self.dirty_dirs = None;
            }
        }
        let mut dirs: Vec<_> = changes
            .dirs
            .into_iter()
            .filter_map(|id| Some((id, tree.directories.get(&id)?)))
            .collect();
        dirs.sort_unstable_by_key(|(_, path)| core::cmp::Reverse(path.components().count()));
        for (id, path) in dirs {
            if path.starts_with(&upper)
                && self.stage.is_opaque(id)
                && self.opaque_markers.insert(id)
            {
                File::create_new(path.join(OPAQUE_MARKER))?;
            }
            fs::set_permissions(path, tree.directory_modes[&id].clone())?;
        }
        Ok(())
    }
}

fn remove_xattr(path: &Path, key: &std::ffi::CStr) -> io::Result<()> {
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // Both C strings live across the no-follow removal on the private inode.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[rstest::rstest]
    fn file_attributes_and_symlink_times_survive_replay() -> io::Result<()> {
        use sha2::{Digest, Sha256};
        let (_temp, root, mut writer) = super::super::tests::fixture()?;
        let template = &root.template;
        let mut parent = Replica::new(template)?;
        writer
            .commit(Operation::Create {
                directory: 2,
                name: b"empty".to_vec(),
                mode: 0o600,
                owner: Some((1, 2)),
            })
            .unwrap();
        writer
            .commit(Operation::Symlink {
                directory: 2,
                name: b"link".to_vec(),
                target: "empty".into(),
                owner: (1, 2),
            })
            .unwrap();
        let attr = |object, name: &[u8], value| Operation::FileXattr {
            object,
            name: name.to_vec(),
            value,
        };
        let cursor = writer.bytes().len();
        for op in [
            attr(4, b"user.test", Some(vec![])),
            attr(3, b"user.test", None),
            attr(3, b"user.containers.override_stat", Some(vec![])),
            attr(3, b"user.pvisor.virtual_node", Some(vec![])),
            attr(3, b"user.overlay.opaque", Some(vec![])),
            attr(3, b"user.bad\0name", Some(vec![])),
            attr(3, b"user.test", Some(vec![0; model::FILE_XATTR_MAX + 1])),
            Operation::Chmod {
                object: 4,
                mode: 0o600,
            },
        ] {
            assert!(writer.commit(op).is_err());
            assert_eq!(writer.bytes().len(), cursor);
        }
        writer.commit(attr(3, b"user.test", Some(vec![]))).unwrap();
        writer
            .commit(Operation::Rename {
                from_directory: 2,
                from: b"link".to_vec(),
                to_directory: 2,
                to: b"renamed".to_vec(),
                replace: false,
                whiteout: None,
            })
            .unwrap();
        for (object, time) in [(3, 23456), (4, 34567)] {
            writer
                .commit(Operation::SetTimes {
                    object,
                    atime: Duration::from_secs(12345),
                    mtime: Duration::from_secs(time),
                })
                .unwrap();
        }
        let bytes = writer.bytes();
        parent.advance(bytes.len(), 0, Versions::None, |buf, at| {
            buf.copy_from_slice(&bytes[at..at + buf.len()]);
            Ok(())
        })?;
        let dir = template.scratch.path();
        let digest = parent.export(dir)?;
        let child = Checkpoint::open(
            dir,
            parent.end,
            Sha256::new(),
            Sha256::digest(digest).into(),
            None,
        )?
        .materialize(template)?;
        for replica in [&parent, &child, &parent.fork(template)?] {
            let target = replica.upper().join("empty");
            assert_eq!(guest_stat::read_named(&target, c"user.test")?, Some(vec![]));
            assert_eq!(target.metadata()?.mtime(), 23456);
            assert_eq!(
                replica.upper().join("renamed").symlink_metadata()?.mtime(),
                34567
            );
        }
        Ok(())
    }

    #[rstest::rstest]
    #[case::private_socket(false, false)]
    #[case::shared_socket(true, false)]
    #[case::private_fifo(false, true)]
    #[case::shared_fifo(true, true)]
    fn endpoint_checkpoint_preserves_identity_and_allows_rebind(
        #[case] shared: bool,
        #[case] fifo: bool,
    ) -> io::Result<()> {
        use sha2::{Digest, Sha256};
        let (_temp, root, mut writer) = super::super::tests::fixture()?;
        let template = &root.template;
        let mut parent = Replica::new(template)?;
        let advance = |replica: &mut Replica, bytes: &[u8]| {
            replica.advance(bytes.len(), 0, Versions::None, |buf, at| {
                buf.copy_from_slice(&bytes[at..at + buf.len()]);
                Ok(())
            })
        };
        let endpoint = |mode| {
            let directory = 2;
            let name = b"endpoint".to_vec();
            let owner = (41, 42);
            if fifo {
                Operation::Fifo {
                    directory,
                    name,
                    mode,
                    owner,
                }
            } else {
                Operation::Socket {
                    directory,
                    name,
                    mode,
                    owner,
                }
            }
        };
        let Outcome::Created(object) = writer.commit(endpoint(0o600)).unwrap() else {
            unreachable!()
        };
        assert!(writer.commit(endpoint(0o600)).is_err());
        assert!(
            writer
                .commit(Operation::Resize { object, size: 1 })
                .is_err()
        );
        writer
            .commit(Operation::SetAttrs {
                object,
                uid: 123,
                gid: 456,
                mode: 0o660,
            })
            .unwrap();
        advance(&mut parent, writer.bytes())?;
        let mut child = if shared {
            let dir = template.scratch.path();
            let digest = parent.export(dir)?;
            Checkpoint::open(
                dir,
                parent.end,
                Sha256::new(),
                Sha256::digest(digest).into(),
                None,
            )?
            .materialize(template)?
        } else {
            parent.fork(template)?
        };
        let check = |replica: &Replica, expected: (u32, u32, u16)| -> io::Result<()> {
            let path = replica.upper().join("endpoint");
            let attr = path.symlink_metadata()?;
            assert_eq!(attr.file_type().is_socket(), !fifo);
            assert_eq!(attr.file_type().is_fifo(), fifo);
            assert_eq!(attr.mode() & 0o777, 0o600);
            #[cfg(target_os = "linux")]
            assert_eq!(
                crate::devices::virtio::fs::wal_special_attrs(&replica.upper(), &path)?,
                expected
            );
            #[cfg(target_os = "macos")]
            assert_eq!(
                guest_stat::read(&path)?.unwrap(),
                format!("{}:{}:0{:o}", expected.0, expected.1, expected.2).as_bytes()
            );
            Ok(())
        };
        check(&child, (123, 456, 0o660))?;
        writer
            .commit(Operation::Unlink {
                directory: 2,
                name: b"endpoint".to_vec(),
            })
            .unwrap();
        assert!(
            writer
                .commit(Operation::Chmod {
                    object,
                    mode: 0o600
                })
                .is_err()
        );
        assert_ne!(
            writer.commit(endpoint(0o640)).unwrap(),
            Outcome::Created(object)
        );
        advance(&mut child, writer.bytes())?;
        check(&child, (41, 42, 0o640))?;
        check(&parent, (123, 456, 0o660))
    }

    #[rstest::rstest]
    fn replay_buffers_contiguous_runs_and_flushes_pending_writes() -> io::Result<()> {
        let mut file = ReplayFile::new(tempfile::tempfile()?);
        let mut expected = vec![0; 64 * 1024];
        for (i, chunk) in expected.chunks_mut(model::CHUNK_BYTES).enumerate() {
            chunk.fill(i as u8 + 1);
            file.write((i * model::CHUNK_BYTES) as u64, chunk)?;
        }
        assert_eq!(file.file.metadata()?.len(), 0);
        file.write(expected.len() as u64, b"tail")?;
        assert_eq!(file.file.metadata()?.len(), 0);
        assert_eq!(file.data.len(), expected.len() + 4);
        assert_eq!(file.extents.len(), 2);
        assert_eq!(file.extents[0].offset, 0);
        assert_eq!(file.extents[0].len, expected.len());
        assert_eq!(file.extents[1].offset, expected.len() as u64);
        assert_eq!(file.extents[1].len, 4);
        file.flush()?;
        assert!(file.data.is_empty());
        assert!(file.extents.is_empty());
        expected.extend_from_slice(b"tail");
        let mut actual = vec![0; expected.len()];
        file.file.read_exact_at(&mut actual, 0)?;
        assert_eq!(actual, expected);
        Ok(())
    }

    #[rstest::rstest]
    fn replay_preserves_sparse_write_order_until_flush() -> io::Result<()> {
        let mut file = ReplayFile::new(tempfile::tempfile()?);
        file.write(4096, b"x")?;
        file.write(0, b"abcd")?;
        file.write(1, b"ZZ")?;
        assert_eq!(file.file.metadata()?.len(), 0);
        file.flush()?;
        let mut actual = vec![0; 4097];
        file.file.read_exact_at(&mut actual, 0)?;
        assert_eq!(&actual[..4], b"aZZd");
        assert_eq!(actual[4096], b'x');
        assert!(actual[4..4096].iter().all(|&byte| byte == 0));
        Ok(())
    }

    #[rstest::rstest]
    #[case::chmod(Operation::Chmod{object:3,mode:0o600})]
    #[case::owner(Operation::SetAttrs{object:3,uid:11,gid:12,mode:0o644})]
    #[case::time(Operation::SetTimes{object:3,atime: Duration::from_secs(10),mtime: Duration::from_secs(20)})]
    #[case::resize(Operation::Resize{object:3,size:1})]
    #[case::replace_xattr(Operation::FileXattr { object: 3, name: b"user.probe".to_vec(), value: Some(b"new".to_vec()) })]
    #[case::remove_xattr(Operation::FileXattr { object: 3, name: b"user.probe".to_vec(), value: None })]
    fn checkpoint_detaches_all_current_names_on_first_mutation(
        #[case] mutation: Operation,
    ) -> io::Result<()> {
        use sha2::{Digest, Sha256};
        let (_temp, root, mut writer) = super::super::tests::fixture()?;
        let template = &root.template;
        let mut parent = Replica::new(template)?;
        let advance = |replica: &mut Replica, bytes: &[u8]| {
            replica.advance(bytes.len(), 0, Versions::None, |buf, at| {
                buf.copy_from_slice(&bytes[at..at + buf.len()]);
                Ok(())
            })
        };
        for op in [
            Operation::Create {
                directory: 2,
                name: b"seed".to_vec(),
                mode: 0o640,
                owner: Some((1, 2)),
            },
            Operation::FileXattr {
                object: 3,
                name: b"user.probe".to_vec(),
                value: Some(b"a\0b".to_vec()),
            },
            Operation::Write {
                object: 3,
                offset: 0,
                data: b"abc".to_vec(),
            },
        ] {
            writer.commit(op).unwrap();
        }
        advance(&mut parent, writer.bytes())?;
        let key = c"user.probe";
        let original = Some(b"a\0b".to_vec());
        let spare = parent.fork(template)?;
        assert_eq!(
            guest_stat::read_named(&spare.upper().join("seed"), key)?,
            original
        );
        let dir = template.scratch.path();
        let digest = parent.export(dir)?;
        let cp = Checkpoint::open(
            dir,
            parent.end,
            Sha256::new(),
            Sha256::digest(digest).into(),
            None,
        )?;
        let mut replica = cp.materialize(template)?;
        let sibling = cp.materialize(template)?;
        let source = sibling.upper().join("seed");
        let m = source.metadata()?;
        let owner = guest_stat::read(&source)?;
        for op in [
            Operation::Rename {
                from_directory: 2,
                from: b"seed".to_vec(),
                to_directory: 2,
                to: b"moved".to_vec(),
                replace: false,
                whiteout: None,
            },
            Operation::Link {
                directory: 2,
                name: b"link".to_vec(),
                object: 3,
            },
        ] {
            writer.commit(op).unwrap();
        }
        advance(&mut replica, writer.bytes())?;
        let moved = replica.upper().join("moved");
        let link = replica.upper().join("link");
        assert_eq!(m.ino(), moved.metadata()?.ino());
        assert_eq!(m.ino(), link.metadata()?.ino());
        writer.commit(mutation.clone()).unwrap();
        advance(&mut replica, writer.bytes())?;
        let private = moved.metadata()?;
        assert_ne!(private.ino(), m.ino());
        assert_eq!(private.ino(), link.metadata()?.ino());
        let expected = match &mutation {
            Operation::FileXattr { value, .. } => value.clone(),
            _ => original.clone(),
        };
        assert_eq!(guest_stat::read_named(&link, key)?, expected);
        assert_eq!(guest_stat::read_named(&source, key)?, original);
        match mutation {
            Operation::FileXattr { .. } => {}
            Operation::Chmod { .. } => assert_eq!(private.mode() & 0o777, 0o600),
            Operation::SetAttrs { .. } => {
                assert_eq!(guest_stat::read(&link)?.unwrap(), b"11:12:0644")
            }
            Operation::SetTimes { .. } => assert_eq!(private.mtime(), 20),
            Operation::Resize { .. } => assert_eq!(fs::read(&link)?, b"a"),
            _ => unreachable!(),
        }
        assert_eq!(fs::read(&source)?, b"abc");
        assert_eq!(source.metadata()?.mode(), m.mode());
        assert_eq!(source.metadata()?.mtime(), m.mtime());
        assert_eq!(guest_stat::read(&source)?, owner);
        Ok(())
    }

    #[rstest::rstest]
    #[case::write(Operation::Write {object: 3, offset: 0, data: vec![b'x']})]
    #[case::resize(Operation::Resize {object: 3, size: 1})]
    #[case::chmod(Operation::Chmod {object: 3, mode: 0o600})]
    #[case::owner(Operation::SetAttrs {object: 3, uid: 11, gid: 12, mode: 0o644})]
    #[case::time(Operation::SetTimes {object: 3, atime: Duration::from_secs(1), mtime: Duration::from_secs(2)})]
    fn spare_detaches_local_versions_before_mutation(
        #[case] mutation: Operation,
    ) -> io::Result<()> {
        let (_temp, root, mut writer) = super::super::tests::fixture()?;
        let mut active = Replica::new(&root.template)?;
        let mut spare = Replica::new(&root.template)?;
        let replay = |replica: &mut Replica, bytes: &[u8], versions: Versions<'_>| {
            replica.advance(bytes.len(), 0, versions, |buf, at| {
                buf.copy_from_slice(&bytes[at..at + buf.len()]);
                Ok(())
            })
        };
        for op in [
            Operation::Create {
                directory: 2,
                name: b"seed".to_vec(),
                mode: 0o640,
                owner: Some((1, 2)),
            },
            Operation::Write {
                object: 3,
                offset: 0,
                data: b"abcd".to_vec(),
            },
            Operation::Resize { object: 3, size: 3 },
            Operation::Link {
                directory: 2,
                name: b"link".to_vec(),
                object: 3,
            },
        ] {
            writer.commit(op).unwrap();
        }
        let mut ids = BTreeSet::new();
        replay(&mut active, writer.bytes(), Versions::Capture(&mut ids))?;
        let links = active.pin_versions(ids);
        replay(&mut spare, writer.bytes(), Versions::Refresh(&links))?;
        drop(links);
        let old = active.upper().join("seed");
        let alias = spare.upper().join("link");
        let original = old.metadata()?;
        let owner = guest_stat::read(&old)?;
        assert_eq!(original.nlink(), 4);
        assert_eq!(alias.metadata()?.ino(), original.ino());
        assert_eq!(fs::read(&alias)?, b"abc");

        writer.commit(mutation).unwrap();
        let mut ids = BTreeSet::new();
        replay(&mut spare, writer.bytes(), Versions::Capture(&mut ids))?;
        assert!(ids.is_empty());
        assert_ne!(alias.metadata()?.ino(), original.ino());
        assert_eq!(
            alias.metadata()?.ino(),
            spare.upper().join("seed").metadata()?.ino()
        );
        assert_eq!(fs::read(&old)?, b"abc");
        assert_eq!(old.metadata()?.mode(), original.mode());
        assert_eq!(old.metadata()?.mtime(), original.mtime());
        assert_eq!(guest_stat::read(&old)?, owner);

        // The retired replica can update its last references in place.
        replay(&mut active, writer.bytes(), Versions::None)?;
        assert_eq!(old.metadata()?.ino(), original.ino());
        assert_eq!(fs::read(&old)?, fs::read(&alias)?);
        assert_eq!(old.metadata()?.mode(), alias.metadata()?.mode());
        assert_eq!(guest_stat::read(&old)?, guest_stat::read(&alias)?);
        Ok(())
    }

    #[rstest::rstest]
    fn replay_flushes_before_resize_and_explicit_times() -> io::Result<()> {
        let (_temp, root, mut writer) = super::super::tests::fixture()?;
        let mut replica = Replica::new(&root.template)?;
        for op in [
            Operation::Create {
                directory: 2,
                name: b"data".to_vec(),
                mode: 0o600,
                owner: None,
            },
            Operation::Write {
                object: 3,
                offset: 0,
                data: b"abcde".to_vec(),
            },
            Operation::Resize { object: 3, size: 2 },
            Operation::Write {
                object: 3,
                offset: 2,
                data: b"!".to_vec(),
            },
            Operation::SetTimes {
                object: 3,
                atime: Duration::from_secs(100),
                mtime: Duration::new(123, 456),
            },
        ] {
            writer.commit(op).unwrap();
        }
        let bytes = writer.bytes();
        replica.advance(bytes.len(), 0, Versions::None, |buf, offset| {
            buf.copy_from_slice(&bytes[offset..offset + buf.len()]);
            Ok(())
        })?;
        let file = replica.upper().join("data");
        let attrs = file.metadata()?;
        assert_eq!((attrs.mtime(), attrs.mtime_nsec()), (123, 456));
        assert_eq!(fs::read(file)?, b"ab!");
        Ok(())
    }

    #[rstest::rstest]
    #[case::last_name(false)]
    #[case::surviving_alias(true)]
    fn replay_keeps_pending_bytes_only_for_live_objects(#[case] alias: bool) -> io::Result<()> {
        let (_temp, root, mut writer) = super::super::tests::fixture()?;
        let mut replica = Replica::new(&root.template)?;
        let mut changes = Changes::default();
        let upper = replica.upper();
        let mut apply = |op, changes: &mut Changes| {
            writer.commit(op).unwrap();
            replica.apply(writer.view().records().last().unwrap(), changes)
        };
        let create = |name: &[u8]| Operation::Create {
            directory: 2,
            name: name.to_vec(),
            mode: 0o644,
            owner: None,
        };
        apply(create(b"temp"), &mut changes)?;
        let pinned = File::open(upper.join("temp"))?;
        apply(
            Operation::Write {
                object: 3,
                offset: 0,
                data: b"pending".to_vec(),
            },
            &mut changes,
        )?;
        apply(create(b"unrelated"), &mut changes)?;
        if alias {
            apply(
                Operation::Link {
                    object: 3,
                    directory: 2,
                    name: b"alias".to_vec(),
                },
                &mut changes,
            )?;
        }
        apply(
            Operation::Unlink {
                directory: 2,
                name: b"temp".to_vec(),
            },
            &mut changes,
        )?;
        assert_eq!(pinned.metadata()?.len(), 0);
        changes.flush_writes()?;
        assert_eq!(pinned.metadata()?.len(), if alias { 7 } else { 0 });
        if alias {
            assert_eq!(fs::read(replica.upper().join("alias"))?, b"pending");
        }
        Ok(())
    }

    #[rstest::rstest]
    #[case::last_name(false)]
    #[case::surviving_alias(true)]
    fn replay_defers_sparse_writes_and_drops_unlinked_objects(
        #[case] alias: bool,
    ) -> io::Result<()> {
        let (_temp, root, mut writer) = super::super::tests::fixture()?;
        let mut replica = Replica::new(&root.template)?;
        let mut changes = Changes::default();
        let upper = replica.upper();
        let mut apply = |op, changes: &mut Changes| {
            writer.commit(op).unwrap();
            replica.apply(writer.view().records().last().unwrap(), changes)
        };
        apply(
            Operation::Create {
                directory: 2,
                name: b"temp".to_vec(),
                mode: 0o644,
                owner: None,
            },
            &mut changes,
        )?;
        let pinned = File::open(upper.join("temp"))?;
        apply(
            Operation::Write {
                object: 3,
                offset: 0,
                data: b"pending".to_vec(),
            },
            &mut changes,
        )?;
        apply(
            Operation::Write {
                object: 3,
                offset: 4096,
                data: b"x".to_vec(),
            },
            &mut changes,
        )?;
        assert_eq!(pinned.metadata()?.len(), 0);
        if alias {
            apply(
                Operation::Link {
                    object: 3,
                    directory: 2,
                    name: b"alias".to_vec(),
                },
                &mut changes,
            )?;
        }
        apply(
            Operation::Unlink {
                directory: 2,
                name: b"temp".to_vec(),
            },
            &mut changes,
        )?;
        assert_eq!(pinned.metadata()?.len(), 0);
        changes.flush_writes()?;
        if alias {
            let data = fs::read(replica.upper().join("alias"))?;
            assert_eq!(data.len(), 4097);
            assert_eq!(&data[..7], b"pending");
            assert_eq!(data[4096], b'x');
            assert!(data[7..4096].iter().all(|&byte| byte == 0));
        } else {
            assert_eq!(pinned.metadata()?.len(), 0);
        }
        Ok(())
    }

    #[rstest::rstest]
    #[case::write(Operation::Write { object: 3, offset: 0, data: b"after!".to_vec() }, b"after!")]
    #[case::resize(Operation::Resize { object: 3, size: 3 }, b"bef")]
    fn missing_materialization_path_rejects_publication(
        #[case] operation: Operation,
        #[case] expected_retry: &[u8],
    ) -> io::Result<()> {
        let (_temp, root, mut writer) = super::super::tests::fixture()?;
        writer
            .commit(Operation::Create {
                directory: 2,
                name: b"file".to_vec(),
                mode: 0o644,
                owner: None,
            })
            .unwrap();
        writer
            .commit(Operation::Write {
                object: 3,
                offset: 0,
                data: b"before".to_vec(),
            })
            .unwrap();
        let window = Arc::new(tempfile::tempfile()?);
        let stage = |bytes: &[u8]| -> io::Result<u64> {
            let end = bytes.len() as u64;
            window.write_all_at(bytes, WAL_HEADER_SIZE as u64)?;
            window.write_all_at(&end.to_le_bytes(), 0)?;
            Ok(end)
        };
        let first_end = stage(writer.bytes())?;
        root.commit_batch_with_barrier(&window, first_end, |_| Ok(()))?;
        let target = root.target.join("file");
        let inode = target.metadata()?.ino();

        let mut publication = root.cursor.lock().unwrap();
        let mut spare = publication.wait_for_spare(REFRESH_TIMEOUT)?.unwrap();
        assert!(spare.stage.tree.names.remove(&3).is_some());
        publication.refresh = Some(spawn_refresh(move || Ok(spare))?);
        drop(publication);

        writer.commit(operation).unwrap();
        let next_end = stage(writer.bytes())?;
        let error = root
            .commit_batch_with_barrier(&window, next_end, |_| panic!("failed replay was published"))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(target.metadata()?.ino(), inode);
        assert_eq!(fs::read(&target)?, b"before");
        {
            let publication = root.cursor.lock().unwrap();
            assert_eq!(publication.end as u64, first_end);
            assert_eq!(root.synced(), first_end);
        }

        root.commit_batch_with_barrier(&window, next_end, |_| Ok(()))?;
        assert_eq!(fs::read(&target)?, expected_retry);
        Ok(())
    }

    #[rstest::rstest]
    fn replay_releases_object_indexes_only_after_the_last_name() -> io::Result<()> {
        let (_temp, root, mut writer) = super::super::tests::fixture()?;
        let mut replica = Replica::new(&root.template)?;
        let mut apply = |replica: &mut Replica, ops: Vec<Operation>| -> io::Result<()> {
            for op in ops {
                writer.commit(op).unwrap();
            }
            let bytes = writer.bytes();
            replica.advance(bytes.len(), 0, Versions::None, |buf, offset| {
                buf.copy_from_slice(&bytes[offset..offset + buf.len()]);
                Ok(())
            })
        };
        let create = |name: &[u8]| Operation::Create {
            directory: 2,
            name: name.to_vec(),
            mode: 0o644,
            owner: Some((123, 456)),
        };
        let unlink = |name: &[u8]| Operation::Unlink {
            directory: 2,
            name: name.to_vec(),
        };
        apply(
            &mut replica,
            vec![
                create(b"file"),
                Operation::Link {
                    directory: 2,
                    name: b"alias".to_vec(),
                    object: 3,
                },
                unlink(b"file"),
                Operation::Write {
                    object: 3,
                    offset: 0,
                    data: b"live".to_vec(),
                },
            ],
        )?;
        assert_eq!(fs::read(replica.upper().join("alias"))?, b"live");
        assert!(replica.stage.tree.guest_attrs.contains_key(&3));

        apply(
            &mut replica,
            vec![
                create(b"new"),
                Operation::Rename {
                    from_directory: 2,
                    from: b"new".to_vec(),
                    to_directory: 2,
                    to: b"alias".to_vec(),
                    replace: true,
                    whiteout: None,
                },
                Operation::PrivateData {
                    data: b"orphan".to_vec(),
                },
                Operation::Whiteout {
                    directory: 2,
                    name: b"hidden".to_vec(),
                },
            ],
        )?;
        assert_eq!(fs::read(replica.upper().join("alias"))?, b"");
        assert!(replica.upper().join(".wh.hidden").is_file());
        apply(&mut replica, vec![unlink(b"alias"), unlink(b"hidden")])?;
        let tree = &replica.stage.tree;
        assert!(tree.names.is_empty());
        assert!(tree.guest_attrs.is_empty());
        assert!(tree.whiteouts.is_empty());
        assert_eq!(fs::read_dir(replica.upper())?.count(), 0);
        Ok(())
    }
}
